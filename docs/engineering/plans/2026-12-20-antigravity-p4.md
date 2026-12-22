# Antigravity P4 原会话远程接入与操控 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 用户仍从自己的终端启动 `agy`，可在兔维斯中读写已核实的原会话、管理待发和处理已验证的交互，App 保留阅读、简短回复目标和官方交接。

**Architecture:** P4a 沿用现有配对、会话卡、正文和文件读取。P4b 由桌面核实窗口、服务、原会话和当前回合，统一登记动作及正式回执，CLI 用同服务的短时官方交互客户端作为候选，App 独立验证。P4c 按真实待办对象逐项开放，手机只提交用户确认的决定。

**Tech Stack:** Tauri 2、Rust 2021、Axum、Tokio、rusqlite、sysinfo、serde、React 19、TypeScript、Vitest、Testing Library。优先用现有依赖。

**Spec:** [接入总则 P4](../specs/2026-12-15-antigravity-integration.md#p4-原生远控与官方跳转) 和 [分端设计与逐端验收](../specs/2026-12-19-antigravity-remote-options.md#逐端验收) 均须阅读。对照 [AG-R、AG-S、AG-M 证据](../evidence/antigravity/功能证据矩阵.md#p4-按通道和操作登记)、[P4a 和 D21 验收基线](../acceptance/2026-12-19-antigravity-p3-p4a-manual-checklist.md)、[总规](../../MASTER-PLAN.md) 和 [#225](https://github.com/jarvislee90s-dot/tuvis/issues/225)。

**2026-12-21 实施进度**　已进入实现与隔离验证。各步和验收标准独立勾选，勾选范围限于各任务所列证据。12 月 20 日 macOS 专用试验见[功能证据矩阵](../evidence/antigravity/功能证据矩阵.md)。本轮未安排实机，Windows 交叉编译和受控配对都不能替代产品验收。双端现有会话业务写入仍关闭，未发布。

## Global Constraints

- 2026-12-20 基线为 `docs/antigravity-integration-spec`，HEAD `ffa43fcb` **加当前工作区的未提交文件**。执行前核对 `git status -sb -uall` 和关键文件是否在场。仅检出 HEAD 会缺失本计划依赖的内容。
- 编制期说明：本次交付为计划。既有会话写入仍为关闭状态。执行时先确认本批授权范围，取证、写宿主、开放生产入口和发布分别判断。保留用户改动，不改 `docs/MASTER-PLAN.md`，不自行提交、推送、重置、清理仓库或编辑 Issue。每任务以差异审查替代自动提交。
- 遵守 [AGENTS.md](../../../AGENTS.md) 与 D21–D24。原生专测不使用屏读、模拟键序或无头代投。按 [CLI 原生探测规范](../../../.agents/skills/cli-native-capability-probe/SKILL.md) 记录 N0–N5。D23 对四家 CLI 的准入不外推。默认不注册 `PreToolUse`，不覆盖用户 `statusLine`，监听器退出 0、标准输出和错误输出均为空。
- macOS、Windows 分开取证。CLI 1.6.1、App 2.42.0 是 macOS 实验版本。D21 的签名、默认安装路径及 `agy` 1.5.32+ 约束只适用于新建和首句。共享服务必须另验实际能力、当前程序身份与实效。交叉编译不能代签 Windows 实机。
- P4a 的原 App 正文、两端历史和 D21 新建必须持续可用。历史页无写入口、无外跳。每次增加 200 条，最多 1,000 条，保留有界读取、未完成步骤过滤和读取前后复核。遵守 L1 零活宿主不解析、L2 内容缓存与时间叠加分离、L3 无界目录打开前按 24 小时预过滤。
- 只操作已配对且授权有效的本人设备和对应主机。桌面解析目录、进程和程序路径，禁止接收任意命令、参数、端口、转发地址或登录态。外跳仅用户点击，不能代发正文。禁止借用 DSH/ZCode 的官方控制台转发例外。
- 仅对已证实的空闲会话直发。忙时 CLI 普通消息留本地，按 D24 自然结束且确认可输入后只派一条，再等该条对应回合结束。App 忙时保留手机草稿，不建本地队列。仅已验证的停止或插队能打断当前轮。
- 本地编辑、清稿、翻题、选项变化和放弃不向宿主写。附件上传是单独的主机文件写入，单文件 20 MiB。原动作可能已提交时只读核对，同文不代替动作身份。审计不存凭据、原始链接、完整提示词和敏感答案。
- 所有测试用影子目录、合成会话、独立账号和测试设备。禁止访问日常 `~/.gemini`、`~/.tuvis`。本计划不修改采集域。若范围另经批准涉及 `src-tauri/src/services/usage/**`，先停止 `pnpm tauri:dev`。
- 不做 ACP 托管、`--print`、私有协议转发、模型或权限扩权、新增通用远程终端。App 不做附件发送、排队、插队、停止、模型切换。仅复用其已开放的文件预览。未证实的动作服务端也必须拒绝。

---

## 如何执行和判定完成

本计划按可单独验证的工作包组织。先读本节，再按任务编号执行。每个代码任务在实际分支的测试中加入给出的最小断言，并补齐本任务列出的集成场景。代码块是新增接口或关键决策的最小实现，路径与调用点以本工作区为准。所有新接口均为兔维斯内部设计，不声称 Google 已提供同名方法。

| 工作包 | 任务 | 可独立验收的结果 |
| --- | --- | --- |
| 入口及归属 | [01–06](#task-01--只读基线与逐操作准入) | 负向门禁、进程分型、一次性设置、按窗观察、两端实际对端识别 |
| P4a 增量 | [07–09](#task-07--活动-cli-阅读文件与归档回归) | 活动 CLI 正文和文件、官方交接、D21 与历史防回归 |
| P4b 共用基础及 CLI 发送 | [10–15](#task-10--先判定共享-cli-能否安全派发分平台定案) | 平台取证、动作登记、投递与核对、配对接口、手机正文输入 |
| CLI 待发与附件 | [16–20](#task-16--cli-待发暂停和恢复持久化) | 持久待发、派发和编辑、沿用附件上传与路径引用 |
| App 轻量回复 | [21–22](#task-21--app-原实例直发资格先排除历史副本) | 独立判断原实例契约，证据通过后再交付简短回复 |
| P4c 逐操作 | [23–28](#task-23--审批卡按原请求允许一次或拒绝) | 审批、题组、模式、计划决定、停止与插队分别验收 |
| 交付 | [29–30](#task-29--停用撤权热重启和资源回收) | 真实入口、停用恢复、跨端回归与文档核对 |

[跳到逐端验收表](#逐端验收与交付记录) · [查看数据与接口约定](#接口总览)。每个工作包都可在职责边界内停下验收，不要求把 30 项作为一次改动交付。

**三种记录分开。** ① 代码测试通过只勾该步。② 探测任务可得出“有证据可用”“受阻”“证实不支持”之一，记录版本、范围、正反例和停止原因才算取证结束。③ 操作交付必须有该平台真实产品入口的正例和负例，待测或拒绝成功都不算正向通过。某一路受阻时继续其他独立任务，保留该路的未勾项。App 可选卡片不阻塞简单回复。原站操作成功不能勾选兔维斯直接回复。

**接力规则。** 任务 01 是共同起点。02–06 可与 08–09 的 App 回归并行。10 未通过时仍可做 11–15 的纯逻辑、假宿主集成与只读降级，不能交付生产发送。21 从 01 后即可独立取证，不依赖 CLI 成功。23–28 的取证可与 P4b 并行，产品开放要复用 11–14 的授权、审计与回读。28 依赖 16–18，中断后发送分支另依赖 27。每项先在下文的文件清单定位，再按任务内的精确路径修改。

### 文件与边界

| 路径 | 职责 |
| --- | --- |
| `src-tauri/src/adapter/antigravity.rs`、`src-tauri/src/monitor/antigravity/`、`src-tauri/src/monitor/hook_listener.rs` | 在既有 P2 观察链上分型、辨认视图、保留原会话代际。观察层不启动业务客户端 |
| `src-tauri/src/services/antigravity_remote.rs`、`src-tauri/src/commands/antigravity.rs`、`src/components/settings/AntigravityRemoteSettingsCard.tsx` | 保留 App 单实例外跳。共享配置、CLI 绑定各用独立函数与独立存储 |
| 新增 `src-tauri/src/services/antigravity_control/` | `mod.rs` 公开内部类型，`config.rs` 管配置，`peer.rs` 和平台子文件管实际连接，`admission.rs` 管能力，`transport.rs` 和平台子文件管临时客户端，`receipt.rs` 管正式回读 |
| 新增 `src-tauri/src/database/dao/antigravity_control.rs`、`src-tauri/src/services/antigravity_control/queue.rs` | 使用同一 SQLite 连接和事务管理动作、附件引用、待发与暂停。通用终端派发器不能领取这些行 |
| `src-tauri/src/remote/antigravity.rs`、`src-tauri/src/remote/content/antigravity.rs` | 配对读取、文件、归档。读与写各自判定，保留既有 `Scope` 的前后复核 |
| 新增 `src-tauri/src/remote/antigravity_control/` | `mod.rs` 接配对路由，`dispatch.rs` 负责派发，`outbox.rs` 管队列接口，`uploads.rs` 复用通用附件，`pending.rs` 映射待办。写入只经过此入口 |
| `src/mobile/AntigravityDetail.tsx`、新增 `src/mobile/antigravity/` | 专用详情保留读取与官方交接，新增小型输入、队列和待办组件。复用 `src/mobile/attachments.ts`、`src/mobile/api.ts` 和既有工作区样式 |
| `src-tauri/src/remote/server/tests/antigravity_readonly.rs`、新增 `src-tauri/src/remote/server/tests/antigravity_control.rs`、`tests/mobile/` | 检查原拒绝表、已配对路由、真实页面点击。只用测试数据库和可计数的假宿主 |
| `docs/engineering/evidence/antigravity/功能证据矩阵.md`、[19 项逐端验收](../specs/2026-12-19-antigravity-remote-options.md#逐端验收) | 前者维护事实，后者给验收要求。本计划末尾逐端表填产品结果，不把执行日志写进设计 |

### 接口总览

以下名字为计划新增。Rust 服务类型从 `crate::services::antigravity_control` 导入，写端统一使用无歧义的 `sessionId`、服务端签发的短期不透明 `binding` 和用户确认后冻结的 `actionId`。字段采用 camelCase，未知操作、未知字段、缺失身份和旧端不识别的版本均拒绝。不得从请求体信任设备、目录或 PID。主机与会话身份均由桌面复核。

| 手机入口（统一前缀 `/m/api/v1`） | 输入与输出 | 生产边界 |
| --- | --- | --- |
| 既有 GET `/session-messages`、`/session-files`、`/file` | 沿用现有目标、页码和文件参数，正文元数据新增可选 `control` | 归档不带可写元数据。旧客户端沿用原只读字段 |
| GET `/antigravity/view` | `expected_host_id,session_id` → `ControlView` | 只读刷新当前能力、待办、暂停与队列版本，不能启动会话或变更路由 |
| POST `/antigravity/actions` | `ActionRequest` → `Receipt` | 文本、待办、模式、停止等按种类走各自资格。无资格时拒绝，不能转通用写接口 |
| GET `/antigravity/receipt` | `expected_host_id,session_id,action_id` → `Receipt` | 只核对该设备原动作，查询不得重发 |
| GET / POST `/antigravity/outbox` | GET 同 view 的查询，POST `QueueEdit` → `OutboxView` | 只对 CLI 本地未发项开放。写请求也须做身份、修订和动作防重 |
| 既有 POST `/session-attachment` | `agent_type=antigravity`、会话、主机、文件名、当前绑定及原始字节 → 现有上传回执和 `objectId` | 只在 CLI 附件单独准入后接通。其他工具、App、归档与未声明新绑定的旧请求保持原行为 |

### 隔离命令与检查方法

以下命令从仓库根执行。使用 Node.js ≥22.22.2、项目锁文件、已安装的 Rust 工具链和依赖。每个测试终端先运行一次下列片段。macOS 和 Windows 分别开独立的测试环境。缺少工具链时记录环境阻断，不能把零测试命中当绿灯。

```bash
set -e
export TUVIS_P4_ROOT="$(mktemp -d /tmp/tuvis-p4.XXXXXXXX)"
export CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}" RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}"
export HOME="$TUVIS_P4_ROOT/home" USERPROFILE="$TUVIS_P4_ROOT/home" CFFIXED_USER_HOME="$TUVIS_P4_ROOT/home"
export TMPDIR="$TUVIS_P4_ROOT/tmp/" TUVIS_HOME="$TUVIS_P4_ROOT/tuvis"
export XDG_CONFIG_HOME="$HOME/.config" XDG_CACHE_HOME="$HOME/.cache"
export XDG_DATA_HOME="$HOME/.local/share" XDG_STATE_HOME="$HOME/.local/state"
export GEMINI_HOME="$HOME/.gemini" ANTIGRAVITY_GEMINI_DIR="$HOME/.gemini"
unset ANTIGRAVITY_APP_DATA_DIR
mkdir -p "$HOME" "$TMPDIR" "$TUVIS_HOME" "$GEMINI_HOME" "$XDG_CONFIG_HOME" "$XDG_CACHE_HOME" "$XDG_DATA_HOME" "$XDG_STATE_HOME"
test "$HOME" = "$TUVIS_P4_ROOT/home" && test "$TUVIS_HOME" = "$TUVIS_P4_ROOT/tuvis"
```

全库测试另需在上述初始化完成后执行 `export TUVIS_HOME="${TMPDIR}tuvis" && mkdir -p "$TUVIS_HOME"`，确保应用影子目录位于临时目录内。Windows 实机环境沿用下文。

```powershell
$ErrorActionPreference = 'Stop'
$env:TUVIS_P4_ROOT = Join-Path ([IO.Path]::GetTempPath()) ('tuvis-p4-' + [guid]::NewGuid().ToString('N'))
if (!$env:CARGO_HOME) { $env:CARGO_HOME = Join-Path $env:USERPROFILE '.cargo' }
if (!$env:RUSTUP_HOME) { $env:RUSTUP_HOME = Join-Path $env:USERPROFILE '.rustup' }
$env:HOME = Join-Path $env:TUVIS_P4_ROOT 'home'
$env:USERPROFILE = $env:HOME
$env:TUVIS_HOME = Join-Path $env:TUVIS_P4_ROOT 'tuvis'
$env:TEMP = Join-Path $env:TUVIS_P4_ROOT 'tmp'
$env:TMP = $env:TEMP
$env:APPDATA = Join-Path $env:HOME 'AppData\Roaming'
$env:LOCALAPPDATA = Join-Path $env:HOME 'AppData\Local'
$env:GEMINI_HOME = Join-Path $env:HOME '.gemini'
$env:ANTIGRAVITY_GEMINI_DIR = $env:GEMINI_HOME
Remove-Item Env:ANTIGRAVITY_APP_DATA_DIR -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force -Path $env:HOME,$env:TUVIS_HOME,$env:TEMP,$env:APPDATA,$env:LOCALAPPDATA,$env:GEMINI_HOME | Out-Null
```

环境变量用于自动化，不保证桌面应用已隔离。真实 App 另设独立配置目录，先核实其主进程持有测试配置、语言服务使用测试根。Windows 真实实验优先专用测试账户。CLI 仅用测试环境的官方签名程序及经用户确认的登录。在独立测试机或隔离账户内测试默认安装路径。未验证隔离时只运行夹具。真实输入前建立空白项目甲和乙，不复制日常授权资料。测试结束只处理本次创建且身份仍一致的临时资源。

先复跑现有基线。三个命令均须命中测试，记录退出码、通过数和实际测试名。

```bash
cargo test --locked --manifest-path src-tauri/Cargo.toml --lib -- agy_p4a agy_history agy_d21 services::antigravity_remote::tests --test-threads=1
cargo test --locked --manifest-path src-tauri/Cargo.toml --bin tuvis-hook-listener --features hook-listener -- antigravity --test-threads=1
pnpm exec vitest run tests/mobile/AntigravityDetail.test.tsx tests/settings/antigravityRemoteSettings.test.tsx tests/mobile/attachments-f-boundary.test.ts
```

本计划编写时上述命令在 macOS 影子目录分别为 22、1、37 项通过。这是起点，不是新增任务的通过记录。Cargo 多个过滤词写在 `--` 之后。每项先只跑该项新增用例，若已有保护使负例直接通过，保留该断言，再补缺失的正例使其失败。无关编译错误、运行环境错误、跳过及零命中均不属于预期失败。

### 任务内约定

- 下方标为“新增”的文件均为建议路径。现有文件附行号或可搜索的定义名，随工作区变化以符号为准。第一个使用新模块的任务负责在相应 `mod.rs` 加入模块声明。所有对外文案同改 `src/i18n/locales/zh.json` 与 `src/i18n/locales/en.json`，避免输出原生异常、地址和路径到日志。
- 测试片段放在列明的文件内。Rust 单元测试就近放入 `#[cfg(test)] mod tests` 并引入 `use super::*;`，远程集成用真实 `router` 和配对夹具。TS 测试用 `vitest` 的 `it/expect/vi`，组件用 `@testing-library/react`。每一步只做一个动作。涉及多平台或多个反例时，每次只跑一行用例，按端登记。长命令可异步等待。
- 每个任务完成后由不同于实施者的审查者核对本任务验收标准。授权、并发、文件边界与最终整体由高级审查角色检查。若采用子代理，由主会话按 AGENTS 约定分派，子代理不得再派。审查不代替实机。勾选前执行 `git diff --check` 和 `git status --short -uall`，新文件还要核对内容和尾随空白。只核对本任务差异，不操作用户已有改动。

## 工作包一　入口、设置与原窗归属

### Task 01 · 只读基线与逐操作准入

> 实施核对　App、CLI 各 35 条通用请求保持拒绝，未开启专用写资格。

**依赖**　无。先复跑本计划基线。

**Files:**
- 修改 `src-tauri/src/services/mod.rs:1–5`，注册 `pub(crate) mod antigravity_control;`。
- 新增 `src-tauri/src/services/antigravity_control/mod.rs`、`src-tauri/src/services/antigravity_control/admission.rs`。
- 测试 `src-tauri/src/services/antigravity_control/admission.rs` 与 `src-tauri/src/remote/server/tests/antigravity_readonly.rs:7–113`。

**Interfaces:**
- Consumes　现有 `crate::session::ProcessForm::{App,Cli}`。读取标识沿用 `parse_session_id(&str) -> Option<(ProcessForm,u64,u32,&str)>`。
- Produces　新增 `Operation`、`admit(ProcessForm, Operation, bool, bool) -> bool`。由服务模块导出。两个布尔参数是本次绑定有效、该操作在当前平台与形态已有授权且证据充分，不接受手机提供。

- [x] **Step 1　写失败用例。** 先锁定 App 无队列、CLI 普通发送与其他能力相互独立。

```rust
#[test]
fn agy_p4_t01_scope() {
    use crate::session::ProcessForm::{App, Cli};
    assert!(admit(Cli, Operation::Send, true, true));
    assert!(!admit(App, Operation::Queue, true, true));
    assert!(!admit(Cli, Operation::Approve, true, false));
    assert!(!admit(Cli, Operation::Send, false, true));
}
```

- [x] **Step 2　确认失败。** 执行 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t01 -- --test-threads=1`。应命中 `agy_p4_t01` 并因本任务断言未满足或新接口未定义而失败。

- [x] **Step 3　实现最小规则。** 在 admission.rs 实现形态上限。生产中没有经核对的证据时一律传 false。不要删掉 `remote/api.rs` 的通用拒绝分支。

```rust
use crate::session::ProcessForm;
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Operation {
    Send, Queue, Attach, Approve, Reject, Answer, Mode, AcceptPlan,
    ReturnPlan, Stop, Steer
}
pub(crate) fn admit(form: ProcessForm, op: Operation, bound: bool, verified: bool) -> bool {
    bound && verified && (form == ProcessForm::Cli ||
        matches!(op, Operation::Send | Operation::Approve | Operation::Reject | Operation::Answer))
}
```

- [x] **Step 4　复跑并核对。** 重跑 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t01 -- --test-threads=1`，须命中目标用例且全部通过。追加测试枚举所有操作，分别关闭绑定、平台资格和设备授权。再执行 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4a_server_rejects`。

- [x] **验收标准**　初始 App 和 CLI 各 35 个原拒绝请求仍为 403，扫描、起进程、入队和文件写入计数均为 0。后续只给专用路由和经过独立授权的 CLI 上传例外。

### Task 02 · 识别真实窗口，排除服务端和短时投递进程

> 实施核对　两套程序名各测 31 组，覆盖 AG-R10 明列反例。未取得原始 17 组独立清单，无法逐字比对。

**依赖**　01。

**Files:**
- 修改及测试 `src-tauri/src/adapter/antigravity.rs:58–235,954–1155`。
- 新增 `src-tauri/src/adapter/antigravity/launch.rs`，从适配器声明 `mod launch;`。
- 回归 `src-tauri/src/monitor/antigravity/discovery.rs:374–446,591–640`。

**Interfaces:**
- Consumes　现有 `ProcessSnapshotItem.cmd: Vec<String>`、`is_short_lived_cli_command(&[String]) -> bool`，AG-R10 的 17 组 argv 与两种程序名。
- Produces　`launch::classify(args: &[String]) -> Launch`，只传不含程序名的参数。另提供 `is_delivery(pid: u32, started: u64) -> bool` 与 `register_delivery(pid: u32, started: u64) -> DeliveryGuard`，守卫 Drop 删除精确代际。

- [x] **Step 1　写失败用例。** 把 `--add-dir project acp`、`--model usage`、`--prompt=x`、`server run`、`--hub`、`--no-server`、`--server`、`agentview`、D21 首句和多个同名 PID 作为独立用例。

```rust
#[test]
fn agy_p4_t02_classify() {
    let case = |s: &str| classify(&s.split_whitespace().map(String::from).collect::<Vec<_>>());
    assert_eq!(case("--add-dir project acp"), Launch::Other);
    assert_eq!(case("--model usage"), Launch::Default);
    assert_eq!(case("--prompt-interactive=hi"), Launch::Default);
    assert_eq!(case("--server"), Launch::Shared);
    assert_eq!(case("server run"), Launch::Other);
}
```

- [x] **Step 2　确认失败。** 执行 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t02 -- --test-threads=1`。应命中 `agy_p4_t02` 并因本任务断言未满足或新接口未定义而失败。

- [x] **Step 3　实现最小规则。** 复用现有带值参数表，补齐官方 CLI 的 `--add-dir`、`--settings`、`--agent`、`--conversation`、`--project`、`--prompt-interactive`、`-i` 等。先跳过参数值，再解析位置子命令，保留现有短命名单和 helper 过滤。

```rust
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Launch { Default, Shared, Independent, AgentView, Other }
pub(super) fn classify(args: &[String]) -> Launch {
    let mut argv = vec![String::from("agy")];
    argv.extend_from_slice(args);
    if super::is_short_lived_cli_command(&argv) { return Launch::Other; }
    let mut it = args.iter();
    let mut kind = Launch::Default;
    while let Some(a) = it.next() {
        match a.split('=').next().unwrap_or("") {
            "--hub" | "--print" | "--prompt" | "-p" | "--remote-agent" => return Launch::Other,
            "--server" => kind = Launch::Shared,
            "--no-server" => kind = Launch::Independent,
            v if super::CLI_VALUE_FLAGS.contains(&v) => {
                if !a.contains('=') && it.next().is_none() { return Launch::Other; }
            }
            v if v.starts_with('-') => continue,
            "agentview" => return if kind == Launch::Independent { kind } else { Launch::AgentView },
            _ => return Launch::Other,
        }
    }
    kind
}
```

- [x] **Step 4　复跑并核对。** 重跑 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t02 -- --test-threads=1`，须命中目标用例且全部通过。为无效互斥参数和未知值补保守分支。用按代际的内部登记排除本次客户端，不按参数组合误删用户自行开的同构窗口。执行 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib -- agy_p2_process_discovery session_scan_contract_tests agy_p2_multi_cli`。

- [x] **验收标准**　两套 argv 均通过。无进程零解析，辅助程序、Hub、服务和自有短时客户端新增业务卡为 0。用户同目录 A/B 独立，旧代退出不丢另一张卡。

### Task 03 · 桌面一次性配置与可逆停用

> 实施核对　三档回读、恢复和外改保护已测，缺双平台普通新窗实测。

**依赖**　01。与 02 可并行。

**Files:**
- 新增及测试 `src-tauri/src/services/antigravity_control/config.rs`。修改 `src-tauri/src/commands/antigravity.rs:14–38`、`src-tauri/src/lib.rs:395–403`、`src/lib/api/antigravity.ts:108–117`。
- 修改 `src/components/settings/AntigravityRemoteSettingsCard.tsx:1–140`、`src/tauri-mock.ts:256–270`、`src/i18n/locales/zh.json`、`src/i18n/locales/en.json`。
- 测试 `tests/settings/antigravityRemoteSettings.test.tsx`。

**Interfaces:**
- Consumes　`statusline_config_path(home: &Path) -> PathBuf`、`trusted_create_program() -> Result<VerifiedCli, &'static str>`（异步）。只复用签名和程序固定能力，另验官方共享参数。由服务层返回修订，手机无权写共享设置。
- Produces　桌面命令 `read_agy_shared() -> Result<SharedView,String>`、`change_agy_shared(expected: String, mode: String) -> Result<SharedView,String>`，返回 `SharedView { mode: String, revision: String, owned: bool }`。TS 用 `readAgyShared(): Promise<SharedView>` 和 `changeAgyShared(expected: string, mode: string): Promise<SharedView>`。

- [x] **Step 1　写失败用例。** 以缺省、已有 attach、自定义状态行、文件损坏和外部并发写为夹具。

```rust
#[test]
fn agy_p4_t03_preserve() {
    let doc = serde_json::json!({"statusLine":{"command":"mine"},"other":7});
    let changed = patch_mode(&doc, "auto-start").unwrap();
    assert_eq!(changed["statusLine"], doc["statusLine"]);
    assert_eq!(changed["other"], 7);
    assert!(patch_mode(&doc, "force").is_none());
}
```

- [x] **Step 2　确认失败。** 执行 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t03 -- --test-threads=1`。应命中 `agy_p4_t03` 并因本任务断言未满足或新接口未定义而失败。

- [x] **Step 3　实现最小规则。** 设置页展示保持独立、仅连接、自动启动及服务留驻说明。读取不落盘。仅显式确认后在配置写锁中复核修订、保存原字段是否存在及旧值、同目录临时文件替换、重新读取。停用时先撤销本工具操作资格，仅还原仍由本次配置拥有的字段。用现有 settings 表独立保存本工具的配置原值、最近写入值与文件修订，不能备份原文件全文到日志。

```rust
fn patch_mode(v: &serde_json::Value, mode: &str) -> Option<serde_json::Value> {
    if !matches!(mode, "off" | "attach" | "auto-start") { return None; }
    let mut copy = v.clone();
    copy.as_object_mut()?.insert("sharedServer".into(), serde_json::json!(mode));
    Some(copy)
}
```

- [x] **Step 4　复跑并核对。** 重跑 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t03 -- --test-threads=1`，须命中目标用例且全部通过。在设置测试里断言 `expect(vi.mocked(invoke)).not.toHaveBeenCalledWith("change_antigravity_target", expect.anything())`（沿用文件顶部的 IPC mock），只检查共享设置命令的参数和回读。执行 `pnpm exec vitest run tests/settings/antigravityRemoteSettings.test.tsx`。

- [ ] **验收标准**　三档分别保存并重新读取。外部修订变化、未知档位、配置损坏或链接替换时零覆盖。停用不终止服务或任务，不影响 App 外跳、D21 和其他字段。真实双平台各验证一次普通启动。

### Task 04 · 按窗口保存状态观察，兼容旧帧

> 实施核对　按窗观察、旧帧兼容和静默退出已核，Windows 原机待验。

**依赖**　02。与设置面板独立。

**Files:**
- 修改 `src-tauri/src/bin/tuvis-hook-listener.rs:56–76`、`src-tauri/src/monitor/hook_listener.rs:592–753` 和 `src-tauri/src/monitor/antigravity/statusline.rs:27–51,196–273`。
- 测试 `src-tauri/src/bin/tuvis-hook-listener.rs:262–307`、`src-tauri/src/monitor/antigravity/statusline.rs`。

**Interfaces:**
- Consumes　`parse_statusline_stdin(raw: &str) -> Option<ParsedStatusLine>`，现有 `StatusLineFrame` 只有会话、状态和时间，旧文件名仅按 conversation_id 分组。
- Produces　新增 `view_slot(pid: u32, born: u64) -> Option<String>` 和 `read_view_frames(dir: &std::path::Path) -> Vec<ViewFrame>`，`ViewFrame { pid: u32, born: u64, frame: StatusLineFrame }`。born 是系统创建标识，不拿帧到达秒数代替。

- [x] **Step 1　写失败用例。** 同一会话两个窗口须能并存。用同一 PID 的两个代际、伪造输入里的 pid、无父链和迟到旧帧做对照。

```rust
#[test]
fn agy_p4_t04_distinct_view() {
    assert_ne!(view_slot(12, 20), view_slot(12, 21));
    assert_ne!(view_slot(12, 20), view_slot(13, 20));
    assert!(view_slot(0, 20).is_none());
    assert!(view_slot(12, 0).is_none());
}
```

- [x] **Step 2　确认失败。** 执行 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t04 -- --test-threads=1`。应命中 `agy_p4_t04` 并因本任务断言未满足或新接口未定义而失败。

- [x] **Step 3　实现最小规则。** 监听器从系统实际父链取得唯一 CLI 进程，遇 shell 中转逐级验证，不信任 stdin 自报身份。保留旧帧给 P2，另以独立前缀原子发布按窗口分槽的观察文件，主进程复核签名、出生标记、当前目标及相同身份的写入先后。空 ID 或切换先使旧槽失效，不把历史状态补成已绑定。

```rust
fn view_slot(pid: u32, born: u64) -> Option<String> {
    (pid != 0 && born != 0).then(|| format!("ag-view-{pid}-{born}.json"))
}
```

- [x] **Step 4　复跑并核对。** 重跑 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t04 -- --test-threads=1`，须命中目标用例且全部通过。执行 `cargo test --locked --manifest-path src-tauri/Cargo.toml --bin tuvis-hook-listener --features hook-listener`，向临时 helper 重放含正文的合成载荷，检验输出长度和实际事件文件。

- [x] **验收标准**　旧帧只供观察。双窗均能定位，代际变化或父链不明不写入可用身份，临时投递视图不覆盖原窗。零提示词、零凭据、零 stdout/stderr，用户自定义状态行不改。

### Task 05 · macOS 共享服务与原窗双向归属

> 实施核对　AG-S02–11 与 AG-S13 覆盖独立窗、连接和换代，仅认 macOS 专用根 N2。

**依赖**　02、04。

**Files:**
- 新增 `src-tauri/src/services/antigravity_control/peer.rs`、`src-tauri/src/services/antigravity_control/peer/macos.rs`，修改 `src-tauri/src/services/antigravity_control/mod.rs`。
- 修改 `src-tauri/src/services/antigravity_quota.rs:402–457` 仅复用并提取发布者验证和程序固定逻辑，不改额度刷新或 D21 下限。
- 测试 `src-tauri/src/services/antigravity_control/peer.rs` 与 `docs/engineering/evidence/antigravity/功能证据矩阵.md` 的 AG-S02–06、09、11 对照。

**Interfaces:**
- Consumes　`VerifiedCli::still_current(&self) -> bool`、04 的 `ViewFrame`，`parse_session_id` 返回的启动秒仅用于交叉比对。
- Produces　`ProcessKey { pid:u32, born:u64 }`，`Peer { view:ProcessKey, service:ProcessKey, root:String, cwd:std::path::PathBuf }`，均派生 Clone/Debug/PartialEq/Eq。`peer::resolve(view: &ViewFrame, cwd: &std::path::Path) -> Result<Peer, &'static str>`。

- [x] **Step 1　写失败用例。** 加入同项目两个窗口、同 SID 两个视图、旧服务仍活、端口重用、单向记录、连接换代等夹具。

```rust
#[test]
fn agy_p4_t05_reverse() {
    assert!(paired((52001,4400), (4400,52001), 40,40));
    assert!(!paired((52001,4400), (4400,52002), 40,40));
    assert!(!paired((52001,4400), (4400,52001), 40,41));
}
```

- [x] **Step 2　确认失败。** 执行 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t05 -- --test-threads=1`。应命中 `agy_p4_t05` 并因本任务断言未满足或新接口未定义而失败。

- [x] **Step 3　实现最小规则。** 对已归属的签名程序只读执行 `agy server status`。在签名与版本有效且进程仍在时，从两侧系统连接快照取已建立回环连接。按地址族、双端地址、进程身份过滤后才比较端口。CLI 可有多条连接，按唯一服务代际归并。扫描前后任一 PID、创建时间、路径、原会话或工作区身份漂移即弃用。

```rust
fn paired(view: (u16,u16), server: (u16,u16), before: u64, after: u64) -> bool {
    before != 0 && before == after && view.0 != 0 && view.1 != 0
        && view == (server.1, server.0)
}
```

- [x] **Step 4　复跑并核对。** 重跑 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t05 -- --test-threads=1`，须命中目标用例且全部通过。macOS 隔离实验先开独立窗口，再打开共享服务，同目录另开两个普通窗口。用活动中的独立任务对照，实测服务重启后旧资格失效，保留前后脱敏对象编号。

- [x] **验收标准**　只能把相互匹配且稳定的已连接窗口标为共享。独立窗、缺证、重启中的服务及不可达状态均不获得写资格。只读发现不负责自动启动服务，无跨平台代签。

### Task 06 · Windows 控制台与实际共享服务归属

> 实施核对　句柄与连接规则经模拟及交叉检查，缺 Windows 原生双窗及服务对照。

**依赖**　02、04、05 的共享类型。可先在非 Windows 主机验证纯判断。

**Files:**
- 新增及测试 `src-tauri/src/services/antigravity_control/peer/windows.rs`，修改 `src-tauri/src/services/antigravity_control/peer.rs`。
- 只读参考 `src-tauri/src/services/opencode_native/windows_target.rs`、`src-tauri/src/services/opencode_native/windows_tcp_table.rs`。实证回填 `docs/engineering/evidence/antigravity/功能证据矩阵.md`。

**Interfaces:**
- Consumes　05 的 `ProcessKey`、`Peer` 和 `paired`。用已核实的窗口、观察者父链和官方可执行文件。
- Produces　同一个 `peer::resolve` 在 Windows 选择 `windows::resolve(view: &ViewFrame, cwd: &std::path::Path) -> Result<Peer, &'static str>`。其他平台返回不可用。

- [x] **Step 1　写失败用例。** 测试秒级时间相等但 FILETIME 不同、Terminal 宿主和 CLI PID 不同、同 PID 重用。

```rust
#[test]
fn agy_p4_t06_filetime() {
    assert!(!same_birth(77, 1_000_000_001, 77, 1_000_000_002));
    assert!(!same_birth(77, 5, 78, 5));
    assert!(same_birth(77, 5, 77, 5));
}
```

- [x] **Step 2　确认失败。** 执行 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t06 -- --test-threads=1`。应命中 `agy_p4_t06` 并因本任务断言未满足或新接口未定义而失败。

- [x] **Step 3　实现最小规则。** 将以下规则放在可跨端测试的 peer.rs。Windows 端保留进程句柄和原始创建值，核已签名路径。若实机使用 TCP，从两侧所有者表确认当前服务。若协议使用其他受支持传输，只接受已能核实的实际对端。未证实的传输返回不可用，不能移植 OpenCode 的授权或指纹。

```rust
fn same_birth(pid: u32, born: u64, other_pid: u32, other_born: u64) -> bool {
    pid != 0 && born != 0 && pid == other_pid && born == other_born
}
```

- [ ] **Step 4　复跑并核对。** 重跑 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t06 -- --test-threads=1`，须命中目标用例且全部通过。执行 `cargo check --locked --manifest-path src-tauri/Cargo.toml --target x86_64-pc-windows-gnu --all-targets --features marker-helper`。在 Windows 原生机走两标签页、同目录、进程重启、已有服务和强制独立窗。

- [ ] **验收标准**　测试记录逐端写明原窗口、CLI 和实际服务关系，双窗身份不得交叉。未取得 Windows 实机双向连接证据时仅标“实现待验”，Windows 写资格仍为关。

## 工作包二　P4a 阅读与官方交接

### Task 07 · 活动 CLI 阅读、文件与归档回归

> 实施核对　AG-S15 核实原窗身份与测试配对读取，分页、文件、归档为隔离验证。

**依赖**　02、04。仅依赖可核验的本机原窗读取身份，不能要求用户先开启共享服务。

**Files:**
- 修改 `src-tauri/src/remote/antigravity.rs:148–225,297–441`、`src-tauri/src/remote/content/antigravity.rs:97–247`。
- 修改 `src/mobile/AntigravityDetail.tsx:44–222,294–416`、`src/mobile/api.ts:417–544`。测试 `tests/mobile/AntigravityDetail.test.tsx` 和 `src-tauri/src/remote/antigravity.rs:637–730`。

**Interfaces:**
- Consumes　`Scope::read` 两次校验、`content::antigravity::read_form(home:&Path, root_id:&str, cwd:Option<&str>, limit:usize, before:usize, form:ProcessForm) -> Result<Recorded,&'static str>`。
- Produces　`can_read_live(form: ProcessForm, live: bool, unique: bool) -> bool`，返回体仍是 `SessionMessagesPage`。CLI 的 `reason` 兼容旧值，缺原根不借 App 文件。

- [x] **Step 1　写失败用例。** 沿用 fixture 在两个根写入同 ID、不同正文的 DONE 行和半行。将旧的 CLI 反例细分为仅 App 有文件、CLI 也有本代文件、进程换代三组，不能删除原反例。

```rust
#[test]
fn agy_p4_t07_live_read() {
    assert!(can_read_live(ProcessForm::Cli, true, true));
    assert!(!can_read_live(ProcessForm::Cli, false, true));
    assert!(!can_read_live(ProcessForm::App, true, false));
}
```

- [x] **Step 2　确认失败。** 执行 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t07 -- --test-threads=1`。应命中 `agy_p4_t07` 并因本任务断言未满足或新接口未定义而失败。

- [x] **Step 3　实现最小规则。** 把 Scope 的活性检查扩到两种形态，保留 App 的 live_app。CLI 校验同一原窗口、PID、启动代际和可归属根。payload 按绑定形态给 read_form 传 Some(&binding.cwd)，preview 同步移除仅 App 的限制，保留 D22 的受保护根和授权检查。归档仍传 None。

```rust
fn can_read_live(form: ProcessForm, live: bool, unique: bool) -> bool {
    matches!(form, ProcessForm::App | ProcessForm::Cli) && live && unique
}
```

- [x] **Step 4　复跑并核对。** 重跑 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t07 -- --test-threads=1`，须命中目标用例且全部通过。执行 `pnpm exec vitest run tests/mobile/AntigravityDetail.test.tsx tests/mobile/ArchiveDetail.test.tsx`。用现有 detail、response 夹具在翻页、文件打开中切主机、撤权和恢复原根，验证旧结果被丢弃。

- [x] **验收标准**　已绑定 CLI 可读用户、回答、工具摘要和文件，甲乙不串，未完成行和思考不显示。200 至 1,000 条边界正确。失效后清除旧预览与元数据。归档无控制动作。

### Task 08 · App 实例与 CLI 会话两种官方交接

> 实施核对　App 实例重验与 CLI 拒绝已测，缺双端真实点击、账号和隧道失效对照。

**依赖**　01。CLI 会话定位还依赖 04–06 对应平台的视图证据。

**Files:**
- 修改及测试 `src-tauri/src/services/antigravity_remote.rs:24–84,140–224`、`src-tauri/src/commands/antigravity.rs:14–38`、`src-tauri/src/lib.rs:395–400`、`src-tauri/src/remote/antigravity.rs:325–345`。
- 修改 `src/lib/api/antigravity.ts:108–117`、`src/tauri-mock.ts:256–270`、`src/components/settings/AntigravityRemoteSettingsCard.tsx`、`src/mobile/AntigravityDetail.tsx:15–25,102–165`。测试 `tests/settings/antigravityRemoteSettings.test.tsx`、`tests/mobile/AntigravityDetail.test.tsx`。

**Interfaces:**
- Consumes　`instance_id(raw: &str) -> Option<String>`、`official_url(conn:&Connection, pid:u32, generation:u64) -> Option<String>`。B17 的 App 入口与 B18 的手开 CLI 分开。
- Produces　`cli_locator(raw:&str, current:&str) -> Option<String>` 和桌面 `change_agy_cli_target(session_id:String, url:Option<String>) -> Result<(),String>`。App 保持 `officialUrl`，CLI 用独立字段 `cliOfficialUrl?: string`。

- [x] **Step 1　写失败用例。** 用合成实例 A、会话 x/y 验证重复 p、非官方域、嵌套跳转、账号参数、片段、本地 Hub 地址和开关关闭。

```rust
#[test]
fn agy_p4_t08_url() {
    let url = "https://antigravity.google.com/r/A?p=c%2Fx";
    assert_eq!(cli_locator(url, "x").as_deref(), Some(url));
    assert_eq!(cli_locator(url, "y"), None);
    assert_eq!(cli_locator(&format!("{url}&p=c%2Fx"), "x"), None);
    assert_eq!(instance_id(url).as_deref(), Some("A"));
}
```

- [x] **Step 2　确认失败。** 执行 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t08 -- --test-threads=1`。应命中 `agy_p4_t08` 并因本任务断言未满足或新接口未定义而失败。

- [x] **Step 3　实现最小规则。** 桌面只接受用户在原终端显式开启远控后得到的官方链接。解析仅产生候选，独立复核实例、当前终端代际和原会话后才存最小字段。单独存 CLI 定位，保留现有 App 单槽。手机点击前再取一次同主机同代页面，失效不打开。App 仍只允许纯实例地址。CLI 不在链接中保留任何账号字段，不接受账户包装链接作为会话定位。

```rust
fn cli_locator(raw: &str, current: &str) -> Option<String> {
    let instance = direct_id(raw)?;
    let parsed = reqwest::Url::parse(raw).ok()?;
    let mut hints = parsed.query_pairs().filter(|(k, _)| k == "p");
    let (_, hint) = hints.next()?;
    if hints.next().is_some() || hint.strip_prefix("c/")? != current || !valid_id(current) {
        return None;
    }
    Some(format!("{PREFIX}{instance}?p=c%2F{current}"))
}
```

- [ ] **Step 4　复跑并核对。** 重跑 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t08 -- --test-threads=1`，须命中目标用例且全部通过。执行 `pnpm exec vitest run tests/mobile/AntigravityDetail.test.tsx tests/settings/antigravityRemoteSettings.test.tsx`。实机各做双实例、双窗、关闭隧道、重启、错误账号、浏览器拦截。

- [ ] **验收标准**　App 始终只显示已证实的落点级别。CLI 只有在用户开启、来源及当前状态可核且 A/B 实测不串时才显示「打开此对话」。否则只提示原终端操作。无自动跳转、无原链接日志、无 opener 或 Referer、无草稿携带。

### Task 09 · 守住 D21 新建、历史与旧入口的独立权限

> 实施核对　既有保护直接通过，未改动 D21 授权。新建首句实机另验。

**依赖**　01、07、08。

**Files:**
- 测试 `src-tauri/src/remote/server/tests/antigravity_readonly.rs:7–113,222–408`、`src-tauri/src/remote/antigravity_create.rs:457–520`。
- 测试 `tests/mobile/CreateSessionSheet.test.tsx`、`tests/mobile/ArchiveDetail.test.tsx`、`tests/mobile/AntigravityDetail.test.tsx`。
- 仅在回归时修正 `src-tauri/src/remote/api.rs:21725–22090`、`src/mobile/CreateSessionSheet.tsx:439–449`、`src/mobile/ArchiveDetail.tsx:750–880`。

**Interfaces:**
- Consumes　`test_state() -> Arc<RemoteState>`、`router(Arc<RemoteState>) -> Router`、`paired_cookie(&Arc<RemoteState>, &str) -> String`、`req_raw(method,uri,cookie,body)`，复用 server.rs:3280 的签名。
- Produces　固定测试 `agy_p4_t09_existing_not_create`。复用 `agy_d21_only_guarded_fixed_new_requests_and_idempotent_replay` 的原夹具。

- [x] **Step 1　写失败用例。** 从既有合法受控新建请求体派生“额外携带已有会话”的反例。下段验证原目标不会进入新建入口，再给同一条用例追加对新 `binding` 和旧会话参数的拒绝。

```rust
#[tokio::test]
async fn agy_p4_t09_existing_not_create() {
    let st = test_state();
    let cookie = paired_cookie(&st, "p4-old");
    let body = serde_json::json!({"tool":"antigravity","expectedHostId":TEST_HOST_ID,
        "sessionId":"agy:cli:100:17:a","binding":"old","firstMessage":"test"}).to_string();
    let r = router(st).oneshot(req_raw("POST","/m/api/v1/session-create/guarded",
        Some(&cookie),Some(&body))).await.unwrap();
    assert_eq!(r.status(), 403);
}
```

- [x] **Step 2　确认现有保护。** 执行 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t09 -- --test-threads=1`。原保护应返回 403。若已有断言通过，则保留这条绿灯基线，对新增能力字段串入历史的回归用例先查红。

- [x] **Step 3　实现最小规则。** 现有保护通过时不改原业务代码。用下面的附加正例核对 D21 命令组成。在原 `agy_d21_launch_is_interactive_fixed_program_one_literal_first_argument` 内用原有 Job 实例，首句填入看似参数的文本。

```rust
let args: Vec<_> = command(&job).get_args()
    .map(|v| v.to_string_lossy().into_owned()).collect();
assert_eq!(args, vec![format!("--prompt-interactive={}", job.first)]);
```

- [x] **Step 4　复跑并核对。** 重跑 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t09 -- --test-threads=1`，须命中目标用例且全部通过。执行 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib -- agy_history agy_d21 agy_p4a` 和 `pnpm exec vitest run tests/mobile/CreateSessionSheet.test.tsx tests/mobile/ArchiveDetail.test.tsx`。

- [x] **验收标准**　仅 D21 合法新建可起新窗，首句一次，绝不加共享、远控或历史参数。历史无绑定、上传、发送、删除和外跳。旧请求及禁用时所有写路径无副作用。

## 工作包三　P4b 原会话发送

### Task 10 · 先判定共享 CLI 能否安全派发，分平台定案

> 实施核对　启动形态逐格见矩阵。模拟换代已测，缺双端条件提交和同文归因，不尝试真实错投。

**依赖**　04–06 对应平台通过。只允许授权的隔离合成实验。

**Files:**
- 新增及测试 `src-tauri/src/services/antigravity_control/evidence.rs`，修改 `src-tauri/src/services/antigravity_control/mod.rs`。
- 更新 `docs/engineering/evidence/antigravity/功能证据矩阵.md` 的 B18，直接引用 AG-S05、07–11、AG-M03。

**Interfaces:**
- Consumes　`Operation`、`Peer`。官方启动选项在一个进程启动动作中同时选会话和提交首句，目前没有已验证的原子目标约束。
- Produces　`Proof { scope:bool, before_effect:bool, correlated:bool, no_replay:bool, live:bool }` 与 `Proof::permits(&self) -> bool`。仅桌面内建已审查证据和当前复核可构造。各平台、形态、操作逐格独立，不把通道存在当授权。

- [x] **Step 1　写失败用例。** 先重放旧服务退出、另一代先启动、动作正文完全相同、先撤销配对、切换到忙态这五个负例。

```rust
#[test]
fn agy_p4_t10_after_only() {
    let mut p = Proof { scope:true, before_effect:false, correlated:true,
                        no_replay:true, live:true };
    assert!(!p.permits());
    p.before_effect = true;
    assert!(p.permits());
    p.correlated = false;
    assert!(!p.permits());
}
```

- [x] **Step 2　确认失败。** 执行 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t10 -- --test-threads=1`。应命中 `agy_p4_t10` 并因本任务断言未满足或新接口未定义而失败。

- [x] **Step 3　实现最小规则。** 在 fake 派发器“最后一次校验→首次可能提交”之间设可控屏障，逐次只交换一个因素。先用假宿主验证拒绝。真实环境仅对已经确定的目标使用无害且唯一的短句，无法在效果前保证目标时停止写试验。

```rust
pub(crate) struct Proof {
    pub scope: bool, pub before_effect: bool, pub correlated: bool,
    pub no_replay: bool, pub live: bool,
}
impl Proof {
    pub(crate) fn permits(&self) -> bool {
        self.scope && self.before_effect && self.correlated && self.no_replay && self.live
    }
}
```

- [ ] **Step 4　复跑并核对。** 重跑 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t10 -- --test-threads=1`，须命中目标用例且全部通过。每个平台单列“无需配置、attach 有服务、attach 无服务、auto-start、--no-server”。每次核对原视图、服务代际、原生会话、回合、首次可能写入处、用户记录和错误窗口记录。

- [ ] **验收标准**　取证结束要求每格有结论和脱敏证据。生产通过另要求目标恰好新增 1 条、错误目标 0、旧代 0、撤权后新增 0、重投 0，同文并发可归因。只有事前检查和事后回读、只能凭正文关联、或无法排除换代误投时，记“受阻”，禁止开启该格写入。

### Task 11 · 动作登记、幂等与审计同事务

> 实施核对　影子数据库验证同键重放、设备隔离和审计原子性。

**依赖**　01。基线测试使用内存库和升级前的临时数据库。

**Files:**
- 新增 `src-tauri/src/database/dao/actions.sql`，新增及测试 `src-tauri/src/database/dao/antigravity_control.rs`，注册 `src-tauri/src/database/dao/mod.rs:2–4`。
- 修改 `src-tauri/src/database/schema.rs:7–23` 的幂等初始化。只读复用 `src-tauri/src/database/dao/write_audit.rs:63–86`。

**Interfaces:**
- Consumes　`rusqlite::Connection`，现有 `write_audit::record_conn_checked`。服务器给出 device、host、完整目标与规范化请求摘要，不信任客户端回传摘要。
- Produces　`init_control(c:&rusqlite::Connection) -> rusqlite::Result<()>`、`reserve(c:&rusqlite::Connection, row:&NewAction) -> rusqlite::Result<Reservation>`。`NewAction` 拥有字符串字段 device、host、action、session、scope、kind、fingerprint、phase 和 i64 字段 created_ms。`Reservation::{Fresh,Replay(String),Conflict}`。

- [x] **Step 1　写失败用例。** 建表两次，在两连接临时库并发登记一次。再用相同 action 改正文、目标或工具形态，应冲突。

```rust
#[test]
fn agy_p4_t11_once() -> rusqlite::Result<()> {
    let c = rusqlite::Connection::open_in_memory()?;
    init_control(&c)?;
    init_control(&c)?;
    let sql = "INSERT INTO agy_actions(device,host,action,session,scope,kind,fingerprint,phase,created_ms)
               VALUES('u','h','x','a','v1','send','m','reserved',1)
               ON CONFLICT(device,host,action) DO NOTHING";
    assert_eq!((c.execute(sql,[])?,c.execute(sql,[])?),(1,0));
    Ok(())
}
```

- [x] **Step 2　确认失败。** 执行 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t11 -- --test-threads=1`。应命中 `agy_p4_t11` 并因本任务断言未满足或新接口未定义而失败。

- [x] **Step 3　实现最小规则。** 用 execute_batch 执行下列 DDL。在立即事务里依次登记、复查已有行和写审计。冲突时原记录不变。仅 Fresh 可进入一次派发。若不同动作与现有活动行冲突，返回忙态，不能把唯一索引冲突当成该动作已送达。scope 保存可复核的目标身份摘要，指纹覆盖操作、目标、对象版本、正文与有序附件身份，采用既有 sha2 及有长度边界的编码。

```sql
CREATE TABLE IF NOT EXISTS agy_actions(
 device TEXT NOT NULL, host TEXT NOT NULL, action TEXT NOT NULL,
 session TEXT NOT NULL, scope TEXT NOT NULL, kind TEXT NOT NULL,
 fingerprint TEXT NOT NULL, phase TEXT NOT NULL, created_ms INTEGER NOT NULL,
 native_ref TEXT, reason TEXT, PRIMARY KEY(device,host,action)
);
CREATE UNIQUE INDEX IF NOT EXISTS agy_active_send
 ON agy_actions(host,scope) WHERE kind='send'
 AND phase IN ('reserved','dispatching','accepted','unknown');
```

- [x] **Step 4　登记与审计原子提交。** 将 DDL 放入同目录新增的 `actions.sql`。用下列函数跟库初始化同路径加载。reserve 在同一事务取回已有的 session、scope、kind、fingerprint，仅全等才返回 Replay。不记录原始文本，冲突或提交失败不启动客户端。

```rust
pub(crate) fn init_control(c:&rusqlite::Connection) -> rusqlite::Result<()> {
    c.execute_batch(include_str!("actions.sql"))
}
fn audit_reserve(tx:&rusqlite::Transaction<'_>, a:&NewAction, device_name:&str)
    -> rusqlite::Result<()> {
    crate::database::dao::write_audit::record_conn_checked(
        tx,a.created_ms,&a.device,device_name,"antigravity",&a.session,
        "agy_native",&a.kind,&a.fingerprint,"reserved")
}
```

- [x] **Step 5　复跑并核对。** 重跑 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t11 -- --test-threads=1`，须命中目标用例且全部通过。模拟审计落盘失败使事务回滚。重启先核对未结项，已可能派发的转 unknown，不能回到 queued。新建、升级、重复初始化后原 P1、P3、D21 数据不变。

- [x] **验收标准**　同键同请求只有 1 次 Fresh，重放只返回原状态，改内容或换会话得 409。相同正文不同动作先后各一次，另一设备不能读取或改写原动作。审计失败时首次派发数为 0，结算失败不报成功。

### Task 12 · 正式结果、并发同文与未知回执

> 实施核对　受控回读区分受理、生效与未知。真实动作关联不足，保持关闭。

**依赖**　10、11。

**Files:**
- 新增及测试 `src-tauri/src/services/antigravity_control/receipt.rs`，修改 `src-tauri/src/database/dao/antigravity_control.rs`。
- 读取 `src-tauri/src/monitor/antigravity/transcript.rs:49–87,170–208`、`src-tauri/src/monitor/antigravity/current.rs:301`。

**Interfaces:**
- Consumes　11 的主键、目标和写前水位。沿用 `transcript::completed(&serde_json::Value) -> bool`，使用有界读取和同代文件身份。
- Produces　`Outcome::{NotSent,Accepted,Applied,Unknown}`，`classify_receipt(attempted:bool, accepted:bool, same_target:bool, linked:usize) -> Outcome`。`settle(c:&rusqlite::Connection, key:(&str,&str,&str), from:&str, to:&str, native_ref:Option<&str>) -> rusqlite::Result<bool>`。

- [x] **Step 1　写失败用例。** 区分受理、本地回显、确已生效、交付未知。重写原步骤、截断、相同正文并发和重复事件不能各自增加一条成功记录。

```rust
#[test]
fn agy_p4_t12_receipt() {
    use Outcome::*;
    assert_eq!(classify_receipt(false,false,true,0),NotSent);
    assert_eq!(classify_receipt(true,true,true,0),Accepted);
    assert_eq!(classify_receipt(true,false,true,1),Applied);
    assert_eq!(classify_receipt(true,true,false,1),Unknown);
    assert_eq!(classify_receipt(true,true,true,2),Unknown);
}
```

- [x] **Step 2　确认失败。** 执行 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t12 -- --test-threads=1`。应命中 `agy_p4_t12` 并因本任务断言未满足或新接口未定义而失败。

- [x] **Step 3　实现最小规则。** linked 只统计与该动作有独立正式关联、去重后且严格在写前水位之后的原生结果。仅同文时不能传 1。可能已提交但无法区分两个候选时传 2。按完整主键加旧状态进行条件更新，审计同事务，事件只触发回查。

```rust
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Outcome { NotSent, Accepted, Applied, Unknown }
pub(crate) fn classify_receipt(attempted: bool, accepted: bool,
    same_target: bool, linked: usize) -> Outcome {
    use Outcome::*;
    match (attempted, accepted, same_target, linked) {
        (false, false, _, 0) => NotSent,
        (true, _, true, 1) => Applied,
        (true, true, true, 0) => Accepted,
        _ => Unknown,
    }
}
```

- [x] **Step 4　限制晚到的状态更新。** 仅对合法状态迁移调用这条参数化语句。在包含审计的事务里执行，按 device、host、action、旧状态、目的状态、原生结果引用顺序绑定。零行更新时回读原状态，不覆盖新的终态。

```sql
UPDATE agy_actions
SET phase=?5,native_ref=coalesce(native_ref,?6)
WHERE device=?1 AND host=?2 AND action=?3 AND phase=?4
  AND phase IN ('reserved','dispatching','accepted','unknown')
  AND (native_ref IS NULL OR ?6 IS NULL OR native_ref=?6);
```

- [x] **Step 5　复跑并核对。** 重跑 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t12 -- --test-threads=1`，须命中目标用例且全部通过。给 settle 注入晚到的 accepted，不能覆盖 applied。到达对应通道核对预算上限时，受理仍无终态转 unknown，预算由取证记录给出，不从实验中位数推断。

- [x] **验收标准**　未发、受理、生效、未知各有独立断言。重启、超时、旧代迟到结果和断网后重连均只查原动作。重复业务写入数为 0。未能可靠关联时返回未知且保持该写通道关闭。

### Task 13 · 受控官方交互客户端及回收

> 实施核对　macOS 受控 PTY 与单许可已测，缺 Windows 伪控制台和真实交付后回收证据。

**依赖**　05 或 06、10–12。先做模拟客户端和出站前检查。真实分支仅限本平台已准入的形态。

**Files:**
- 新增 `src-tauri/src/services/antigravity_control/transport.rs`、`src-tauri/src/services/antigravity_control/transport/macos.rs`、`src-tauri/src/services/antigravity_control/transport/windows.rs`。
- 修改 `src-tauri/src/services/antigravity_control/mod.rs`，测试 `src-tauri/src/services/antigravity_control/transport.rs`。参考 `src-tauri/src/remote/antigravity_create.rs:56–111`，不调用新建函数。

**Interfaces:**
- Consumes　`Peer`、`Proof::permits`、`VerifiedCli::still_current` 和 02 的临时进程守卫。`job.peer.root` 必须来自当前服务与原视图共同核验的目标。
- Produces　`cli_args(root:&str, body:&str) -> Option<Vec<String>>`。新增 `LaunchJob { peer:Peer, body:String, action:String }`、`launch(job:&LaunchJob, cli:&VerifiedCli, proof:&Proof) -> Result<DeliveryGuard,Outcome>`。DeliveryGuard 增持本次子进程的句柄和回收职责。

- [x] **Step 1　写失败用例。** 用无副作用测试可执行体计数，分别在启动前替换程序、轮换服务、取消设备，在启动后丢回执、原窗先退出、临时端卡住。

```rust
#[test]
fn agy_p4_t13_fixed_argv() {
    let v=cli_args("abc-9","--server & 你好").unwrap();
    assert_eq!(v,["--server","--conversation","abc-9","--prompt-interactive=--server & 你好"]);
    assert!(cli_args("../x","test").is_none());
}
```

- [x] **Step 2　确认失败。** 执行 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t13 -- --test-threads=1`。应命中 `agy_p4_t13` 并因本任务断言未满足或新接口未定义而失败。

- [ ] **Step 3　实现最小规则。** 固定参数只用于 AG-S 验证过的组合。macOS 以现有 libc 管理独立 PTY，Windows 以现有 windows crate 管理经验证的伪控制台。排空输出，不保存原始终端数据。用主机级单许可限制临时客户端数。在业务提交前无法保证同一服务和原对象时拒绝，不先启动带首句的进程试错。

```rust
fn cli_args(root: &str, body: &str) -> Option<Vec<String>> {
    if !crate::monitor::hook_listener::session_id_allowed(root)
        || root.starts_with('-') || body.trim().is_empty() || body.contains('\0') {
        return None;
    }
    Some(vec!["--server".into(), "--conversation".into(), root.into(),
              format!("--prompt-interactive={body}")])
}
```

- [ ] **Step 4　复跑并核对。** 重跑 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t13 -- --test-threads=1`，须命中目标用例且全部通过。加入 2 个同时发起的请求，确认临时端最多 1 个。验证启动时就标记临时视图，失败或结束时释放许可、句柄与登记。用原生关联记录判断交付后退出，未知时有界回收本次进程，只读核对。

- [ ] **验收标准**　原窗不失焦、不关闭，额外 App、额外 Agent、临时卡均为 0。仅本次客户端退出，原回合完成。证明文案在本机进程参数的暴露边界并向用户说明，敏感内容无可接受传递方式则不发。若接口在首个写动作前不能锁定原目标，实机项不勾选。

### 14–28 共用的入参与返回类型

以下类型在 14 定义 Rust 版本，15 定义 TS 版本。位置为新增 `src/mobile/antigravity/api.ts`，Rust 镜像在 `src-tauri/src/remote/antigravity_control/wire.rs`，并由同目录 `mod.rs` 引入。以动作名称为判别字段，Rust 用 `#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase", deny_unknown_fields)]` 的枚举，每个变体展开公共身份字段，避免把未验证的额外字段送下游。枚举的标识和 revision 均为字符串，列表为 Vec，缺省可选字段为 Option。控制路径在当前主机的配对门内，手机只拿不透明目标绑定。以下均是新增契约。

```ts
export type Target = { expectedHostId: string; sessionId: string; binding: string };
export type Ticket = Target & { actionId: string };
export type Answer = { questionId: string; values: string[]; freeText?: string; skip?: boolean };
export type Pending = {
  id: string; revision: string; turn: string; type: "permission" | "questions" | "plan";
  choices: string[]; summary: string; questions: Question[];
};
export type Question = {
  id: string; label: string; values: string[]; multiple: boolean;
  required: boolean; allowText: boolean;
};
export type ActionRequest = Ticket & (
  | { kind: "send"; text: string; objectIds: string[]; queueOnly?: boolean }
  | { kind: "approve" | "reject"; turn: string; id: string; revision: string }
  | { kind: "answer"; turn: string; id: string; revision: string; answers: Answer[] }
  | { kind: "mode"; revision: string; value: string }
  | { kind: "acceptPlan" | "returnPlan"; turn: string; id: string; revision: string; feedback?: string }
  | { kind: "stop"; turn: string }
  | { kind: "steer"; turn: string; itemId: string; revision: string }
);
export type Receipt = {
  hostId: string; sessionId: string; actionId: string;
  state: "notSent" | "queued" | "checking" | "accepted" | "applied" | "unknown"; reason?: string;
};
export type QueueEdit = Ticket & { revision: string } & (
  | { kind: "pause" | "resume" }
  | { kind: "retract" | "takeBack"; itemId: string }
);
export type Draft = { text: string; objectIds: string[] };
export type QueueRow = { itemId: string; summary: string; editable: boolean };
export type OutboxView = {
  hostId: string; sessionId: string; revision: string; paused: boolean;
  items: QueueRow[]; draft?: Draft;
};
export type ControlView = {
  hostId: string; sessionId: string; form: "cli" | "app"; binding?: string;
  turn?: string; phase: "idle" | "busy" | "blocked" | "unknown";
  allowed: Array<ActionRequest["kind"] | "queue" | "attach">;
  currentMode?: string; modes?: string[]; modeRevision?: string;
  pending?: Pending; outbox?: OutboxView; reason?: string;
};
```

- 服务端 `view`、`receipt` 和 `outbox_get` 的 extractor 为 `State<Arc<RemoteState>>, Extension<Arc<Runtime>>, HeaderMap, Query<HashMap<String,String>>`，`actions`、`outbox_edit` 则以 `Json<ActionRequest>`、`Json<QueueEdit>` 代替 Query。均返回 `Result<axum::response::Response, axum::http::StatusCode>`。同时核对原始 query 的重复键，拒绝大小写别名混用、冲突键和客户端声明的目录或进程。成功与失败使用 no-store。
- 01 的 Operation 对应同名动作，Queue 控制本地待发，Attach 控制上传。展示能力还需核本次操作状态，不能把 `allowed` 当成客户端授权。未配对、未启用、目标过期、参数非法、存储不可用分别归为拒绝、拒绝、409、400、503。是否已可能提交由动作行判定，不能由 HTTP 失败推断。
- 新表状态流为 `queued → reserved → dispatching → accepted → applied`。直发从 reserved 开始，已证未发可到 notSent，可能提交无确认时转 unknown。只有尚未派发的 queued 可到 retracted 或 takenBack。认领前复核目标与队列修订，首次可能提交前先持久化 dispatching。已观测到正式结果可以直接 applied。unknown 仅通过原动作只读核对转成确定结果。内部状态不裸发到客户端，reserved/dispatching 对客户端返回 `checking`（核对中），绝不能提示“未发送，可重试”。
- `scope` 是服务端对“主机、形态、真实工作区、服务代际、原生会话”的稳定编码。同一会话的多视图共享派发锁。具体窗口、程序创建身份、配对版本、待办和回合由单项绑定另外校验，不能在视图消失时换窗代发。启动时一旦服务换代，原待发项停止，不按新 scope 重新入队。

- HTTP 处理器定义放在 `src-tauri/src/remote/antigravity_control/mod.rs`，队列方法放在 `outbox.rs`。14 先接 view、actions 和 receipt。16 才注册 outbox。写请求体大小和同设备限流走原有配对门与同类入口约束，不自行开放一个无门禁服务。设备查询失败按存储不可用处理。
- 短时 binding 由服务端持有的映射关联设备、监听代际、视图、工作区及服务创建身份，不将包含这些字段的客户端自报值当成权威。归属、权限、进程或连接改变时同步失效。刷新能力不改变原动作归属。
- 队列编辑提交也要冻结 `actionId`。允许重复核对已提交操作，不能把未知结果转换成一个新动作。多个设备同时编辑同一项时按服务端属主与修订校验，其他设备只能看到获准展示的状态。

### Task 14 · 配对 API、设备复核与停服隔离

> 实施核对　实际配对处理器接受控提供者，已测撤权与停服。缺真实设备到原宿主的派发。

**依赖**　01、05/06、10–13。可用可计数的测试适配器先验服务端。

**Files:**
- 新增 `src-tauri/src/remote/antigravity_control/runtime.rs`、`src-tauri/src/remote/antigravity_control/wire.rs`、`src-tauri/src/remote/antigravity_control/mod.rs`、`src-tauri/src/remote/antigravity_control/dispatch.rs`、`src-tauri/src/remote/server/tests/antigravity_control.rs`。
- 修改 `src-tauri/src/remote/mod.rs:4–32,2875–2912`、`src-tauri/src/remote/server.rs:1811–1818,2146–2174,2672–2675`。测试再跑 `src-tauri/src/remote/server/tests/antigravity_readonly.rs`。

**Interfaces:**
- Consumes　`RemoteState.store`、`gate::extract_device(&HeaderMap) -> Option<String>`、`pairing::device_valid_checked(&Connection,&str,i64) -> rusqlite::Result<bool>` 和 `FreshSessionMode::Forced`。复用 11–13 的动作与结果。
- Produces　`routes() -> axum::Router<std::sync::Arc<RemoteState>>`，`view`、`actions`、`receipt` 三个 Axum handler。`dispatch(st:&RemoteState, runtime:&Runtime, device:&str, request:ActionRequest) -> Result<Receipt,axum::http::StatusCode>`。DTO 按上方契约固定，App 提供者默认拒绝。

- [x] **Step 1　写失败用例。** 在真实配对门内测试禁用时的结构化拒绝，断言响应体，避免仅由未知路由的 fallback 403 蒙混过关。

```rust
#[tokio::test]
async fn agy_p4_t14_no_adapter() {
    let st=test_state();
    let cookie=paired_cookie(&st,"p4-disabled");
    let data=serde_json::json!({"expectedHostId":TEST_HOST_ID,
        "sessionId":"agy:cli:100:17:a","binding":"expired",
        "actionId":"p4-sample-01","kind":"send","text":"ping","objectIds":[]});
    let r=router(st).oneshot(req_raw("POST","/m/api/v1/antigravity/actions",
        Some(&cookie),Some(&data.to_string()))).await.unwrap();
    assert_eq!(r.status(),403);
    assert!(body_string(r).await.contains("antigravity_read_only"));
}
```

- [x] **Step 2　确认失败。** 执行 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t14 -- --test-threads=1`。应命中 `agy_p4_t14` 并因本任务断言未满足或新接口未定义而失败。

- [x] **Step 3　实现最小规则。** 在 api_router 的 fallback 之前 merge 下列路由，继承唯一 gate。使用当前 listener 生命周期的受控适配器和设备存储，不新建第二个 HTTP 服务。处理链为验证设备和主机、查重、强制快照、验证授权及目标、登记动作和审计、派发前复核、执行、只读结算。阻塞 I/O 使用 spawn_blocking，数据库事务不得跨 I/O。

```rust
pub(crate) fn routes() -> axum::Router<std::sync::Arc<crate::remote::server::RemoteState>> {
    use axum::routing::{get,post};
    axum::Router::new()
        .route("/antigravity/view",get(view))
        .route("/antigravity/actions",post(actions))
        .route("/antigravity/receipt",get(receipt))
}
```

- [x] **Step 4　接入运行时与真实授权。** 新增 `src-tauri/src/remote/antigravity_control/runtime.rs`。`Runtime` 在远程监听创建时初始化，与已配对主机共用同一实例。用 Axum Extension 注入到路由，测试构造器默认所有写操作关闭。运行任务和处理器都持有同一代际，listener 退出或设备失效先禁止新动作。每次获取许可后、宿主首次可能生效前再次检查 current、设备和目标。热重启须等待旧端释放许可并核对未决动作，不能让新端并发放出第二个客户端。生产适配器和测试模拟器不能从 HTTP 动态选择。

```rust
use std::sync::atomic::{AtomicU64, Ordering};
pub(crate) struct Runtime {
    pub(crate) epoch: AtomicU64,
    pub(crate) client_slot: tokio::sync::Semaphore,
}
impl Runtime {
    pub(crate) fn new(epoch: u64) -> Self {
        Self { epoch: AtomicU64::new(epoch), client_slot: tokio::sync::Semaphore::new(1) }
    }
    pub(crate) fn current(&self, expected:u64) -> bool {
        expected != 0 && self.epoch.load(Ordering::Acquire) == expected
    }
    pub(crate) fn close_epoch(&self, epoch:u64) {
        if self.epoch.compare_exchange(epoch,0,Ordering::AcqRel,Ordering::Acquire).is_ok() {
            self.client_slot.close();
        }
    }
}
```

- [x] **Step 5　复跑并核对。** 重跑 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t14 -- --test-threads=1`，须命中目标用例且全部通过。执行 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib -- antigravity_readonly antigravity_control`。模拟适配器允许当前 CLI 后，覆盖正确目标、同名 App、错主机、缺设备、撤销、旧 binding、降级快照、重启和 GET 核对。

- [x] **验收标准**　有效请求只派 1 次。未配对、旧目标和停服均在首次业务副作用前拒绝。所有入口 no-store，未知路由不返回静态页面。刷新、轮询、重复 POST、GET 均不重发，其他工具原路由不受影响。

### Task 15 · 手机 CLI 输入与原窗送达核对

> 实施核对　受控浏览器验证双击、草稿和未知回执，原窗真实送达待验。

**依赖**　07、12、14。控制视图缺失时保留旧端读取。

**Files:**
- 新增 `src/mobile/antigravity/api.ts`、`src/mobile/antigravity/Composer.tsx`，修改 `src/mobile/AntigravityDetail.tsx:33–73,100–170,221–300`、`src/mobile/api.ts:417–545`。
- 测试 `tests/mobile/AntigravityDetail.test.tsx` 和新增 `tests/mobile/AntigravityComposer.test.tsx`。保留 `src/mobile/SessionDetail.tsx:596–610` 的专属分支。

**Interfaces:**
- Consumes　14 的 ControlView、ActionRequest、Receipt，现有 `currentPairingEpoch()`、`ApiError`、`SessionMessagesPage`。
- Produces　`fetchAgyView(expectedHostId:string,sessionId:string,signal:AbortSignal):Promise<ControlView>`、`sendAgy(req:ActionRequest,signal:AbortSignal):Promise<Receipt>`、`getAgyReceipt(expectedHostId:string,sessionId:string,actionId:string,signal:AbortSignal):Promise<Receipt>`。`Composer({view,refresh}:{view:ControlView;refresh:()=>void})`。

- [x] **Step 1　写失败用例。** 新增 Vitest 用例，分别模拟旧元数据、只读、新版、重放和晚到响应。点击发送前，修改和清空输入不产生 POST。

```ts
it("agy_p4_t15 applies a receipt only to the matching confirmation", () => {
  const req: Ticket = {expectedHostId:"h",sessionId:"s",binding:"v",actionId:"a"};
  const ok: Receipt = {hostId:"h",sessionId:"s",actionId:"a",state:"applied"};
  expect(ownsReceipt(req,ok,2,2)).toBe(true);
  expect(ownsReceipt(req,{...ok,actionId:"old"},2,2)).toBe(false);
  expect(ownsReceipt(req,ok,2,3)).toBe(false);
});
```

- [x] **Step 2　确认失败。** 执行 `pnpm exec vitest run tests/mobile/AntigravityComposer.test.tsx -t agy_p4_t15`。应命中 `agy_p4_t15` 并因本任务断言未满足或新接口未定义而失败。

- [x] **Step 3　实现最小规则。** 保留旧的只读 capabilities，用可选 `control?: ControlView` 承载新协议。读取 view 后校验主机、sessionId、形态、绑定与页面代际。点击时冻结草稿和动作 ID，重复点击合并。同操作的 unknown 只读 GET，不轮询发送。再次编辑的内容不被旧回执清空。

```ts
export function ownsReceipt(t: Ticket, r: Receipt, before: number, now: number): boolean {
  return before === now && t.expectedHostId === r.hostId &&
    t.sessionId === r.sessionId && t.actionId === r.actionId;
}
```

- [x] **Step 4　实现能力与旧响应兼容。** 在 `src/mobile/antigravity/api.ts` 导出以下选择器。CLI 发送前后检查配对代际及当前目标，异常保留手机草稿。16–18 接通后才允许等待队列。App 入口单独使用 22 的条件。下方 it 放入本任务的测试文件。仅发送 kind=send，选择 queue 时附 queueOnly=true。桌面按最新可用性重新决定直发或留队，不能把原先已选择留队的操作变为直接发送。

```ts
export function cliIntent(v:ControlView | undefined): "send" | "queue" | null {
  if (!v?.binding || v.form!=="cli" || v.pending ||
      v.phase==="blocked" || v.phase==="unknown") return null;
  if (v.phase==="busy" || v.outbox?.paused || v.outbox?.items.length) {
    return v.allowed.includes("queue") ? "queue" : null;
  }
  return v.allowed.includes("send") ? "send" : null;
}
it("agy_p4_t15 does not turn a legacy or busy view into a direct send",()=>{
  const v:ControlView={hostId:"h",sessionId:"s",binding:"b",
    form:"cli",phase:"busy",allowed:["send"]};
  expect(cliIntent(undefined)).toBeNull();
  expect(cliIntent(v)).toBeNull();
  expect(cliIntent({...v,allowed:["send","queue"]})).toBe("queue");
});
```

- [x] **Step 5　复跑并核对。** 重跑 `pnpm exec vitest run tests/mobile/AntigravityComposer.test.tsx -t agy_p4_t15`，须命中目标用例且全部通过。挂载组件用 `const mock = vi.fn(); vi.stubGlobal("fetch", mock)` 记录请求，并用 `mock.mockResolvedValueOnce(response())` 注入现有详情页夹具，覆盖发送中换会话、已受理未生效和撤权。执行 `pnpm exec vitest run tests/mobile/AntigravityDetail.test.tsx`。

- [x] **验收标准**　双击一次业务 POST，未知结果 0 次补发，读回原记录后只显示一条。新草稿不丢失。旧主机、未授权、无绑定、阻断或无法证明可输入时不出现越权动作。

## 工作包四　CLI 本地待发与附件

### Task 16 · CLI 待发、暂停和恢复持久化

> 实施核对　影子数据库重开验证顺序与暂停，未做真实应用重启。

**依赖**　11、12、14。

**Files:**
- 新增 `src-tauri/src/database/dao/outbox.sql`。修改及测试 `src-tauri/src/database/dao/antigravity_control.rs`，修改 `src-tauri/src/database/schema.rs:7–23`。
- 新增 `src-tauri/src/remote/antigravity_control/outbox.rs`，在 `src-tauri/src/remote/antigravity_control/mod.rs` 注册 `/antigravity/outbox` 的 GET 和 POST。

**Interfaces:**
- Consumes　`Ticket`、`QueueEdit`、`OutboxView` 与 11 的主键。仅已绑定并获 Queue 资格的 CLI 允许入队。
- Produces　`init_outbox(c:&rusqlite::Connection) -> rusqlite::Result<()>`、`enqueue(c:&rusqlite::Connection,row:&NewAction,payload:&str) -> rusqlite::Result<i64>`、`set_paused(c:&rusqlite::Connection,host:&str,scope:&str,rev:i64,value:bool) -> rusqlite::Result<bool>`。payload 是序列化的 Draft，不能是拼好签名的完整命令。

- [x] **Step 1　写失败用例。** 同一连接先建表，两个页面持同一修订先后切换暂停，旧修订不能覆盖。

```rust
#[test]
fn agy_p4_t16_pause_cas() -> rusqlite::Result<()> {
    let c=rusqlite::Connection::open_in_memory()?;
    init_control(&c)?;
    init_outbox(&c)?;
    c.execute("INSERT INTO agy_lanes(host,scope) VALUES('h','one')",[])?;
    assert!(set_paused(&c,"h","one",0,true)?);
    assert!(!set_paused(&c,"h","one",0,false)?);
    assert!(set_paused(&c,"h","one",1,false)?);
    Ok(())
}
```

- [x] **Step 2　确认失败。** 执行 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t16 -- --test-threads=1`。应命中 `agy_p4_t16` 并因本任务断言未满足或新接口未定义而失败。

- [x] **Step 3　实现最小规则。** 增加下列 DDL。暂停使用 UPDATE 的 host、scope、revision 三个条件，成功时 revision 加 1，以影响行数 1 为成功。queued 登记、待发插入和审计同事务。队列编辑 actionId 单独做幂等检查，重复请求返回原结果。

```sql
CREATE TABLE IF NOT EXISTS agy_lanes(
 host TEXT NOT NULL, scope TEXT NOT NULL, revision INTEGER NOT NULL DEFAULT 0,
 paused INTEGER NOT NULL DEFAULT 0, waiting_action TEXT, waiting_turn TEXT,
 PRIMARY KEY(host,scope)
);
CREATE TABLE IF NOT EXISTS agy_outbox(
 seq INTEGER PRIMARY KEY AUTOINCREMENT, host TEXT NOT NULL, scope TEXT NOT NULL,
 device TEXT NOT NULL, action TEXT NOT NULL, view_stamp TEXT NOT NULL, payload TEXT NOT NULL,
 UNIQUE(device,host,action),
 FOREIGN KEY(device,host,action) REFERENCES agy_actions(device,host,action)
);
CREATE INDEX IF NOT EXISTS agy_fifo ON agy_outbox(host,scope,seq);
```

- [x] **Step 4　保存暂停与队列版本。** 将建表语句存入新增 `src-tauri/src/database/dao/outbox.sql`。下列函数在编辑事务中运行。队列成员变化同样递增修订。首条入队前幂等建立通道行，若注册或审计失败则整体回滚。

```rust
pub(crate) fn init_outbox(c:&rusqlite::Connection) -> rusqlite::Result<()> {
    c.execute_batch(include_str!("outbox.sql"))
}
pub(crate) fn set_paused(c:&rusqlite::Connection,host:&str,scope:&str,
                         rev:i64,value:bool) -> rusqlite::Result<bool> {
    Ok(c.execute("UPDATE agy_lanes SET paused=?1, revision=revision+1
                  WHERE host=?2 AND scope=?3 AND revision=?4",
                 rusqlite::params![value,host,scope,rev])? == 1)
}
```

- [x] **Step 5　复跑并核对。** 重跑 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t16 -- --test-threads=1`，须命中目标用例且全部通过。在新旧数据库重复初始化，重开后查看原队列。同时以 App 形态 POST 暂停和入队，断言 403 和行数不变。

- [x] **验收标准**　忙时与暂停期可以继续追加，顺序稳定，重启后暂停不丢，同文不同 ID 保留两条。同 ID 最多一条。不同设备的正文和可操作权不串，App 永不建队。

### Task 17 · 自然结束只派一条，旧回合不得唤醒

> 实施核对　受控自然结束只释放一条，真实回合归属未证。

**依赖**　12、13、16。

**Files:**
- 新增及测试 `src-tauri/src/services/antigravity_control/queue.rs`。修改 `src-tauri/src/remote/antigravity_control/dispatch.rs`、`src-tauri/src/database/dao/antigravity_control.rs`。
- 修改 `src-tauri/src/remote/mod.rs:4346–4410` 的监听生命周期，核对 `src-tauri/src/session/model.rs:73–89`。测试 `src-tauri/src/remote/server/tests/antigravity_control.rs`。

**Interfaces:**
- Consumes　`crate::session::TurnTermination`、已证明的原回合身份、`agy_lanes.waiting_action/waiting_turn` 和队首原设备。
- Produces　`can_relay(term:TurnTermination, matched:bool, idle:bool, paused:bool, unsettled:bool) -> bool`、`claim_head(c:&rusqlite::Connection,host:&str,scope:&str,expected_rev:i64) -> rusqlite::Result<Option<i64>>`。

- [x] **Step 1　写失败用例。** 回放 completed、aborted、failed、未决审批、子任务仍忙、迟到的上一轮 completed 和断线。

```rust
#[test]
fn agy_p4_t17_relay() {
    use crate::session::TurnTermination::*;
    assert!(can_relay(Completed,true,true,false,false));
    for term in [Aborted, Failed, SessionEnded] {
        assert!(!can_relay(term,true,true,false,false));
    }
    assert!(!can_relay(Completed,false,true,false,false));
    assert!(!can_relay(Completed,true,true,false,true));
}
```

- [x] **Step 2　确认失败。** 执行 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t17 -- --test-threads=1`。应命中 `agy_p4_t17` 并因本任务断言未满足或新接口未定义而失败。

- [x] **Step 3　实现最小规则。** 事件只唤醒，派发前强刷设备、原窗口、原服务、回合和队首。原回合完成只释放它自己的屏障。立即事务按修订条件认领最小 seq，设置 waiting_action 并将该行改为 reserved。读回实际启动的回合后记 waiting_turn。在此之前不放下一项。手动恢复仅解除用户暂停，不能清未知或换代。暂停前本就空闲且没有前序动作时，显式恢复经再次核实后最多投队首一条，不能伪造 Completed 触发后续条目。

```rust
use crate::session::TurnTermination;
fn can_relay(term: TurnTermination, matched: bool, idle: bool,
             paused: bool, unsettled: bool) -> bool {
    term == TurnTermination::Completed && matched && idle && !paused && !unsettled
}
```

- [x] **Step 4　选取唯一队首。** 在同一写事务读取以下首行。认领前复核队首设备仍有效且 view_stamp 与原对象一致。原项无效时保持暂停并给出原因，不跳过它发送后项。随后以 `WHERE phase='queued'` 更新，影响行数必须为 1。

```sql
SELECT q.seq,q.device,q.action,q.view_stamp
FROM agy_outbox q JOIN agy_lanes l USING(host,scope)
JOIN agy_actions a ON a.device=q.device AND a.host=q.host AND a.action=q.action
WHERE q.host=?1 AND q.scope=?2 AND l.revision=?3 AND l.paused=0
  AND l.waiting_action IS NULL AND l.waiting_turn IS NULL AND a.phase='queued'
ORDER BY q.seq LIMIT 1;
```

- [x] **Step 5　复跑并核对。** 重跑 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t17 -- --test-threads=1`，须命中目标用例且全部通过。并发两个唤醒者及一次手动恢复，放入 A/B/C 三条，分别在回合结束、重复通知和启动恢复时读取派发计数。检查原生服务不运行、手机页面关闭和监听重启。

- [x] **验收标准**　自然结束一次最多派 1 条。重复事件增量 0。B 必须等 A 自己的回合结束，C 同理。未决、已撤权、无原生回合 ID、冲突、旧代和不确定结果均不自动派发。暂停后不影响宿主正在运行的任务。

### Task 18 · 撤回、取回编辑与手机队列操作

> 实施核对　受控取回与派发互斥，手机编辑不自动重发。

**依赖**　15–17。

**Files:**
- 修改 `src-tauri/src/remote/antigravity_control/outbox.rs`、`src-tauri/src/database/dao/antigravity_control.rs`。
- 新增 `src/mobile/antigravity/Outbox.tsx`，修改 `src/mobile/antigravity/api.ts`、`src/mobile/antigravity/Composer.tsx`。
- 测试 `src-tauri/src/remote/server/tests/antigravity_control.rs`、新增 `tests/mobile/AntigravityOutbox.test.tsx`。

**Interfaces:**
- Consumes　`POST /antigravity/outbox` 接受 QueueEdit。桌面确认该项仍属当前设备且为 queued。
- Produces　`editOutbox(edit:QueueEdit,signal:AbortSignal):Promise<OutboxView>`、`restoreDraft(current:Draft,returned:Draft,choice:'keep'|'replace'|'append'):Draft`。任务 20 接入 objectIds。

- [x] **Step 1　写失败用例。** 用已有草稿和两组附件 ID 编写取消、追加、替换测试。决定保留当前稿且不取回时，取消操作必须在 POST 前完成。

```ts
it("agy_p4_t18 restores the queued draft exactly once", () => {
  const a={text:"新",objectIds:["a"]}, b={text:"旧",objectIds:["b"]};
  expect(restoreDraft(a,b,"keep")).toEqual(a);
  expect(restoreDraft(a,b,"replace")).toEqual(b);
  expect(restoreDraft(a,b,"append")).toEqual({text:"新\n旧",objectIds:["a","b"]});
});
```

- [x] **Step 2　确认失败。** 执行 `pnpm exec vitest run tests/mobile/AntigravityOutbox.test.tsx -t agy_p4_t18`。应命中 `agy_p4_t18` 并因本任务断言未满足或新接口未定义而失败。

- [x] **Step 3　实现最小规则。** 使用单事务核对条目身份、修订和 queued 状态，再将原动作改为 retracted 或 takenBack、递增队列修订、移除待发项。仅取回成功时按原设备返回 draft。丢回执按编辑动作 ID 取回同一份结果。手机仅对原会话、原草稿版本应用一次，编辑过程中有新输入则重新让用户选择。

```ts
export function restoreDraft(a:Draft,b:Draft,choice:"keep"|"replace"|"append"):Draft {
  if (choice === "keep") return a;
  if (choice === "replace") return b;
  return {text:[a.text,b.text].filter(Boolean).join("\n"),
          objectIds:[...new Set([...a.objectIds,...b.objectIds])]};
}
```

- [x] **Step 4　让撤回和派发竞争同一行。** POST 编辑时先检查设备、scope 与修订，在同一写事务执行条件更新，?4 只能由服务端映射为 retracted 或 takenBack。零行命中返回冲突并刷新，不返回待发正文。

```sql
UPDATE agy_actions SET phase=?4
WHERE device=?1 AND host=?2 AND action=?3 AND phase='queued'
  AND scope=?5 AND EXISTS(
    SELECT 1 FROM agy_lanes WHERE host=?2 AND scope=?5 AND revision=?6
  );
```

- [x] **Step 5　复跑并核对。** 重跑 `pnpm exec vitest run tests/mobile/AntigravityOutbox.test.tsx -t agy_p4_t18`，须命中目标用例且全部通过。执行 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t18`。新增同名 Rust 测试，用两个连接抢占同一条目，断言 `assert_eq!(usize::from(taken) + usize::from(claimed), 1)`，两个变量分别为取回事务成功和认领拿到该序号。再模拟返回后手机切换主机，不得把原草稿载入新会话。

- [x] **验收标准**　取回与派发只有一个赢家。只撤回不改当前草稿，重新编辑不重发、不叠加来源签名。暂停在刷新后仍可见，已受理项没有撤回按钮。

### Task 19 · 复用项目目录上传并绑定 CLI 原会话

> 实施核对　隔离上传和目录替换已测，Windows 目录句柄仅交叉检查。

**依赖**　05/06、11、14，附件资格另验。

**Files:**
- 修改 `src-tauri/src/remote/api.rs:6414–6469,6723–6819`。新增 `src-tauri/src/remote/antigravity_control/uploads.rs`、`src-tauri/src/database/dao/antigravity_uploads.sql`。
- 修改 `src-tauri/src/database/dao/antigravity_control.rs` 与 `src-tauri/src/remote/attachments.rs:65–107,968–1000`。
- 测试 `src-tauri/src/remote/server/tests/antigravity_control.rs`、`src-tauri/src/remote/server/tests/antigravity_readonly.rs:80–113` 和 uploads.rs。

**Interfaces:**
- Consumes　既有 `session_attachment`，`write_attachment_with_exclude_warning(cwd:&Path,session_id:&str,raw_name:&str,bytes:&[u8]) -> std::io::Result<(PathBuf,Option<String>)>`，`MAX_ATTACHMENT_BYTES`。
- Produces　`folder_key(scope:&str) -> String`。在当前上传路由增加 `interaction_route=antigravity_cli` 与 `x-antigravity-expected-binding`。返回 `{objectId,path,size,excludeWarning?}`，objectId 独立于文件路径。

- [x] **Step 1　写失败用例。** 用含冒号的复合 ID、同项目不同会话和不同服务代际测文件目录分离。

```rust
#[test]
fn agy_p4_t19_folder() {
    let a=folder_key("host/cli:1:a");
    assert_ne!(a,folder_key("host/cli:2:a"));
    assert_ne!(a,folder_key("host/cli:1:b"));
    assert!(!a.contains([':', '/', '\\']));
    assert_eq!(a.len(),68);
}
```

- [x] **Step 2　确认失败。** 执行 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t19 -- --test-threads=1`。应命中 `agy_p4_t19` 并因本任务断言未满足或新接口未定义而失败。

- [x] **Step 3　实现最小规则。** 按已有目标识别先分流，再解析重复键、配对、主机和绑定。任何缺字段、App、归档或未授权请求都在读文件体及写盘前拒绝。服务端以稳定会话 scope 计算文件夹，复用现有路径规则、进度、单文件上限及 Git 本地排除。不要删除 `api.rs:6422` 的整段拒绝，先单独分流新协议，其余旧请求原样拒绝。Windows 用已核实的目录句柄和文件身份，不能假定通用非 Unix 分支已有防替换能力。

```rust
fn folder_key(scope:&str) -> String {
    use sha2::{Digest, Sha256};
    let key:String = Sha256::digest(scope.as_bytes()).iter()
        .map(|b|format!("{b:02x}")).collect();
    format!("agy-{key}")
}
```

- [x] **Step 4　落盘后签发附件身份。** 在新增 `src-tauri/src/database/dao/antigravity_uploads.sql` 及 DAO 初始化里注册下表。创建上传回执前复核原目录和文件身份、设备及 scope。用同一事务关联 action 并写队列，不能把另一个动作已消费的对象再次分配。成功取回时只对原设备和原会话重新确认引用，过期时提示重选。

```sql
CREATE TABLE IF NOT EXISTS agy_uploads(
 object_id TEXT PRIMARY KEY, device TEXT NOT NULL, host TEXT NOT NULL,
 scope TEXT NOT NULL, view_stamp TEXT NOT NULL, folder_key TEXT NOT NULL,
 path TEXT NOT NULL, file_key TEXT NOT NULL, dir_key TEXT NOT NULL,
 size INTEGER NOT NULL CHECK(size BETWEEN 0 AND 20971520),
 fingerprint TEXT NOT NULL, is_image INTEGER NOT NULL,
 state TEXT NOT NULL, expires_ms INTEGER NOT NULL, owner_action TEXT
);
```

- [x] **Step 5　复跑并核对。** 重跑 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t19 -- --test-threads=1`，须命中目标用例且全部通过。保存 objectId 与 device、host、scope、目录和文件身份、服务端路径、长度、内容指纹、绑定版本及状态的对应关系，唯一键为 objectId。并发替换项目根时只撤销本次自有文件。执行 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib -- attachments::tests agy_p4a_server_rejects`。

- [x] **验收标准**　20 MiB 边界成功，超一字节返回 413。文件名含中文、空格及同名时可读且不覆盖。App、归档、伪造路径、旧端和撤权上传有效发布数为 0。CLI 正例仅在项目 .tuvis-attachments 下生成文件，上传本身新增 Agent 消息 0。

### Task 20 · 图片、文件、纯附件与取回再发

> 实施核对　正文与附件取回已测，缺四类原工具读取标记。

**依赖**　18、19。

**Files:**
- 修改 `src/mobile/api.ts:1824–1910`、`src/mobile/attachments.ts:10–57`、`src/mobile/antigravity/Composer.tsx`、`src/mobile/antigravity/Outbox.tsx`。
- 修改 `src-tauri/src/remote/antigravity_control/uploads.rs`、`src-tauri/src/remote/antigravity_control/dispatch.rs`、`src-tauri/src/remote/content/antigravity.rs:12–90,210–246`。
- 新增 `tests/mobile/AntigravityAttachments.test.tsx`，测试 `src-tauri/src/remote/server/tests/antigravity_control.rs`。

**Interfaces:**
- Consumes　`uploadAttachment` 的 options.context 扩展 `{route:'antigravity_cli',bindingToken:string}`，复用 `attachmentMarkup(attachments:PendingAttachment[], separator?:string):string`。
- Produces　`readyIds(items:PendingAttachment[]):string[] | null`，原 `PendingAttachment` 的 `path?: string` 后增加 `objectId?: string`，只接受当前上传回执。桌面 `render_attachments(files:&[(bool,String)]) -> String` 接受已重新核验的图片标志和路径。

- [x] **Step 1　写失败用例。** 先测上传未结束、失败、无 objectId、已就绪和取回后的顺序。

```ts
it("agy_p4_t20 refuses partial uploads", () => {
  const f:PendingAttachment={id:"u",name:"图.png",isImage:true,status:"ready",
    path:"/project/.tuvis-attachments/a/图.png",objectId:"o1"};
  expect(readyIds([f])).toEqual(["o1"]);
  expect(readyIds([f,{...f,id:"v",status:"failed"}])).toBeNull();
  expect(attachmentMarkup([f])).toBe('<image path="'+f.path+'">');
});
```

- [x] **Step 2　确认失败。** 执行 `pnpm exec vitest run tests/mobile/AntigravityAttachments.test.tsx -t agy_p4_t20`。应命中 `agy_p4_t20` 并因本任务断言未满足或新接口未定义而失败。

- [x] **Step 3　实现最小规则。** 先扩展通用 PendingAttachment 类型并把上传返回的 objectId 存入同一条目。仅发送服务端签发的 objectIds 和用户原文。桌面实际投递前重验来源、工作区、文件身份和内容，按下列格式在正文后追加一次。取回时复原文件引用，不从已拼接的文本猜回对象。缺失或变更须用户移除或重选，禁止回退为路径直传。

```ts
export function readyIds(items:PendingAttachment[]):string[] | null {
  if (items.some(f=>f.status!=="ready" || !f.objectId || !f.path)) return null;
  return items.map(f=>f.objectId!);
}
```

- [x] **Step 4　核对投递正文。** 在 uploads.rs 加入以下实现与断言。仅当文本非空才在首个标记前加换行。数据库保存原文和 objectIds，不能在表单取回时重复拼接。

```rust
fn render_attachments(files:&[(bool,String)]) -> String {
    files.iter().map(|(image,path)| {
        let tag=if *image {"image"} else {"file"};
        format!(r#"<{tag} path="{path}">"#)
    }).collect::<Vec<_>>().join("\n")
}
#[test]
fn agy_p4_t20_paths() {
    assert_eq!(render_attachments(&[(true,"a.png".into()),(false,"b.md".into())]),
               "<image path=\"a.png\">\n<file path=\"b.md\">");
}
```

- [x] **Step 5　复跑并核对。** 重跑 `pnpm exec vitest run tests/mobile/AntigravityAttachments.test.tsx -t agy_p4_t20`，须命中目标用例且全部通过。执行 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t20` 和 `pnpm exec vitest run tests/mobile/attachments-f-boundary.test.ts tests/mobile/C07AttachmentUploadLateXhr.test.tsx`。

- [ ] **验收标准**　图片、文件、图文和纯附件四类各自验原工具读到文件内唯一标记。跨目录、过期、重名替换和晚到上传不能串入另一会话。撤回不删除共享文件，排队后丢失不发送残缺消息。

## 工作包五　App 简短回复

### Task 21 · App 原实例直发资格，先排除历史副本

> 实施核对　AG-M10 为同一 App 两条对话的 N4，缺第二实例、重启与断网对照。

**依赖**　01 后独立取证。纯判断和适配器接线分别使用 10、12、14 的类型，无需等 CLI 可写。

**Files:**
- 新增及测试 `src-tauri/src/services/antigravity_control/app.rs`，修改 `src-tauri/src/services/antigravity_control/mod.rs`。
- 核对 `src-tauri/src/services/antigravity_remote.rs:92–150` 和 `src-tauri/src/remote/antigravity.rs:169–225`。回填 `docs/engineering/evidence/antigravity/功能证据矩阵.md` 的 B17。

**Interfaces:**
- Consumes　AG-M06–07、设备和活 App 的原生实例、当前对话与正式回执。另开 CLI 看到同一 ID 和标题的历史样本作为反例。
- Produces　`app_can_send(original:bool, supported:bool, idle:bool, proof:&Proof) -> bool`。新增 `AppPort` 仅表示兔维斯内部受控适配器，方法 `submit(&self, ticket:&Ticket, text:&str) -> Outcome`。没有正式契约的实际环境不提供实现，生产能力保持关闭。

- [x] **Step 1　写失败用例。** 先写四个负例。官方页面可用、会话标题一致、CLI 可加载 ID、只有可读 transcript 均不足以写入。

```rust
#[test]
fn agy_p4_t21_app_limits() {
    let p=Proof{scope:true,before_effect:true,correlated:true,no_replay:true,live:true};
    assert!(!app_can_send(false,true,true,&p));
    assert!(!app_can_send(true,false,true,&p));
    assert!(!app_can_send(true,true,false,&p));
    assert!(app_can_send(true,true,true,&p));
}
```

- [x] **Step 2　确认失败。** 执行 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t21 -- --test-threads=1`。应命中 `agy_p4_t21` 并因本任务断言未满足或新接口未定义而失败。

- [ ] **Step 3　实现最小规则。** 核对已支持的官方 App 对外接口或授权扩展能否同时指定原实例和原会话并取得正式结果。两条同项目会话加第二实例作对照。没有同代归属或官方支持时，停止该端写实验。严禁将网页登录资料、内部服务请求或导入副本接入发送链。

```rust
use super::evidence::Proof;
pub(crate) fn app_can_send(original:bool, supported:bool, idle:bool, proof:&Proof) -> bool {
    original && supported && idle && proof.permits()
}
```

- [ ] **Step 4　复跑并核对。** 重跑 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t21 -- --test-threads=1`，须命中目标用例且全部通过。按平台核对已登录测试实例、用户先在桌面输入、切换会话、重启与断网。分别记录入口、相同 ID 反例和第三方是否有权提交。

- [ ] **验收标准**　取证任务须产出可复核结果。没有正式 App 契约时 N1/N2 明确止步，22 不得勾选产品直发。具备契约后再以隔离原对话一次新增、另一对话零新增和未知零重投申请开放。

### Task 22 · App 详情只提供快速回复和官方交接

> 实施核对　受控配对与忙态拒绝已测，缺真实手机直发。

**依赖**　07、08、11、12、14、15、21。仅 21 通过的平台接真实 AppPort。

**Files:**
- 修改 `src-tauri/src/remote/antigravity_control/dispatch.rs`、`src-tauri/src/services/antigravity_control/app.rs`、`src/mobile/AntigravityDetail.tsx:221–300` 与 `src/mobile/antigravity/Composer.tsx`。
- 测试 `src-tauri/src/remote/server/tests/antigravity_control.rs`、`tests/mobile/AntigravityDetail.test.tsx`、`tests/mobile/AntigravityComposer.test.tsx`。

**Interfaces:**
- Consumes　`ControlView`、`Ticket`、AppPort、`Outcome`、`ownsReceipt` 和既有 `official(meta)`。
- Produces　`appReplyEnabled(v:ControlView):boolean`。只允许 `kind:'send'`、非空文本、空 objectIds 且 queueOnly 不为 true。App 无任何本地队列、上传、插队、终止、改模型入口。

- [x] **Step 1　写失败用例。** 用模拟 AppPort 和手机页面验证不可写时保留阅读、忙时留稿和官方页面返回。

```ts
it("agy_p4_t22 keeps app replies idle-only", () => {
  const v:ControlView={hostId:"h",sessionId:"s",binding:"b",
    form:"app",phase:"idle",allowed:["send"],modes:[]};
  expect(appReplyEnabled(v)).toBe(true);
  expect(appReplyEnabled({...v,phase:"busy"})).toBe(false);
  expect(appReplyEnabled({...v,allowed:[]})).toBe(false);
  expect(appReplyEnabled({...v,binding:undefined})).toBe(false);
});
```

- [x] **Step 2　确认失败。** 执行 `pnpm exec vitest run tests/mobile/AntigravityComposer.test.tsx -t agy_p4_t22`。应命中 `agy_p4_t22` 并因本任务断言未满足或新接口未定义而失败。

- [x] **Step 3　实现最小规则。** 手机和服务端均复核可操作性。已有待办时禁普通提交，保留草稿。只读不显示可提交按钮。原 App 失联时不能走 CLI 分支。外跳后保留草稿和阅读位置，返回时只重读。

```ts
export function appReplyEnabled(v:ControlView):boolean {
  return v.form==="app" && !!v.binding && v.phase==="idle" &&
    !v.pending && v.allowed.includes("send");
}
```

- [x] **Step 4　复跑并核对。** 重跑 `pnpm exec vitest run tests/mobile/AntigravityComposer.test.tsx -t agy_p4_t22`，须命中目标用例且全部通过。执行 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t22`，新增配对用例分别 POST 非空 objectIds、busy、stale 及关闭 AppPort，验证 `assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst),0)`，calls 为模拟适配器的 AtomicUsize。

- [ ] **验收标准**　正向必须由已配对手机发给真实 App，原会话立即可见且仅新增一次。关闭和忙态无队列、无投递，点击外跳零业务写入。无契约时只读和拒绝回归可通过，直接回复交付仍受阻。

## 工作包六　P4c 按对象操作

### Task 23 · 审批卡按原请求允许一次或拒绝

> 实施核对　受控对象过期与并发已测，缺真实允许、拒绝和桌面抢先处理。

**依赖**　01、12、14。CLI 和可选 App 各走独立证据，App 消息资格不继承给审批。

**Files:**
- 新增 `src-tauri/src/remote/antigravity_control/pending.rs`、`src/mobile/antigravity/PendingCard.tsx`，修改 `src-tauri/src/remote/antigravity_control/mod.rs`、`src/mobile/AntigravityDetail.tsx`。
- 测试 pending.rs、`src-tauri/src/remote/server/tests/antigravity_control.rs`、新增 `tests/mobile/AntigravityPending.test.tsx`。

**Interfaces:**
- Consumes　`Pending` 和 `Ticket`。实测原请求 ID、请求修订、目标回合、原工具可选决定、正式处置。`src-tauri/src/monitor/antigravity/current.rs` 的状态只触发刷新。
- Produces　`same_pending(expected:(&str,&str,&str),live:Option<(&str,&str,&str)>) -> bool` 按 turn、id、revision 比较。`PendingPort::decide(&self, req:&ActionRequest) -> Outcome`。

- [x] **Step 1　写失败用例。** 先用真实退出前后可见的脱敏请求结构做夹具。无可用结构时只测无 ID 的拒绝，正例明确使用模拟适配器。

```rust
#[test]
fn agy_p4_t23_approval() {
    let k=("t1","request-A","r1");
    assert!(same_pending(k,Some(k)));
    assert!(!same_pending(k,Some(("t2","request-A","r1"))));
    assert!(!same_pending(k,Some(("t1","request-B","r1"))));
    assert!(!same_pending(k,None));
}
```

- [x] **Step 2　确认失败。** 执行 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t23 -- --test-threads=1`。应命中 `agy_p4_t23` 并因本任务断言未满足或新接口未定义而失败。

- [x] **Step 3　实现最小规则。** 按实例、操作和实际选项映射允许一次与拒绝。复核原对象仍未决才调用已登记适配器。拒绝时不得终止整个回合。禁止显示永久授予或借其他工具的数字键。

```rust
fn same_pending(expected:(&str,&str,&str),live:Option<(&str,&str,&str)>) -> bool {
    !expected.0.is_empty() && !expected.1.is_empty() && !expected.2.is_empty()
        && live == Some(expected)
}
```

- [ ] **Step 4　复跑并核对。** 重跑 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t23 -- --test-threads=1`，须命中目标用例且全部通过。执行 `pnpm exec vitest run tests/mobile/AntigravityPending.test.tsx`。在临时项目以可撤销的单文件改动进行一次允许、一次拒绝，交换顺序并在桌面端先处理。分别登记两端结果。

- [ ] **验收标准**　有正式决定与原请求匹配，成功决定只写一次。请求过期、对象替换和另一端已处理均零补交。仅能看红灯或卡片消失时不判成功，未支持的平台只提示待办。

### Task 24 · 题卡整组提交与仅手机草稿

> 实施核对　受控整组提交、修订和本地草稿已测，缺原生决定。

**依赖**　23 的对象核对与独立 Answer 证据，App 为可选。

**Files:**
- 修改 `src-tauri/src/remote/antigravity_control/pending.rs`、`src/mobile/antigravity/PendingCard.tsx`，新增 `src/mobile/antigravity/answers.ts`。
- 测试 `src-tauri/src/remote/server/tests/antigravity_control.rs`、`tests/mobile/AntigravityPending.test.tsx`。

**Interfaces:**
- Consumes　14 的 Question、Answer 和 Pending。`PendingPort::decide` 针对题组核实真实题型和正式答案。
- Produces　`validGroup(qs:Question[],answers:Answer[]):boolean`，服务端 `valid_group(qs:&[Question], answers:&[Answer]) -> bool` 独立执行同一校验。

- [x] **Step 1　写失败用例。** 同一题组包含必答单选、可选多选、可自由答的题。切题时断言 POST 仍为 0。

```ts
it("agy_p4_t24 refuses stale choices and double answers",()=>{
  const q:Question={id:"q",label:"Pick",values:["a","b"],multiple:false,required:true,allowText:true};
  const a:Answer={questionId:"q",values:["a"]};
  expect(validGroup([q],[a])).toBe(true);
  expect(validGroup([q],[{...a,values:["c"]}])).toBe(false);
  expect(validGroup([q],[{...a,freeText:"b"}])).toBe(false);
  expect(validGroup([q],[{...a,values:[],skip:true}])).toBe(false);
});
```

- [x] **Step 2　确认失败。** 执行 `pnpm exec vitest run tests/mobile/AntigravityPending.test.tsx -t agy_p4_t24`。应命中 `agy_p4_t24` 并因本任务断言未满足或新接口未定义而失败。

- [x] **Step 3　实现最小规则。** 答案按原题序提交，核对题组版本、题目和选项。只有原协议允许才显式跳过选填题。草稿以设备配对代际、主机、会话、题组和修订隔离。手机保留未提交文本，已被桌面处置的旧题组不得自动补交。

```ts
export function validGroup(qs:Question[],answers:Answer[]):boolean {
  if (!qs.length || qs.length!==answers.length || new Set(qs.map(q=>q.id)).size!==qs.length) return false;
  return qs.every((q,i)=>{
    const a=answers[i], hasText=!!a.freeText?.trim();
    if (a.questionId!==q.id || new Set(a.values).size!==a.values.length) return false;
    if (a.skip) return !q.required && !a.values.length && !hasText;
    if (hasText) return q.allowText && !a.values.length;
    return a.values.length>0 && (q.multiple || a.values.length===1) &&
      a.values.every(v=>q.values.includes(v));
  });
}
```

- [x] **Step 4　复跑并核对。** 重跑 `pnpm exec vitest run tests/mobile/AntigravityPending.test.tsx -t agy_p4_t24`，须命中目标用例且全部通过。执行 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t24`。新增 Rust 测试消费与前端完全相同的 JSON 样本，断言 `assert!(!valid_group(&[], &[]))` 并覆盖重复选项、错题序与题组改版。

- [ ] **验收标准**　翻页、修改、清空和放弃零业务写入，最后一次确认只送完整答案组。桌面抢先、超时、旧版本均不补答。只显示聊天问题或缺正式决定时不能出现可提交题卡。

### Task 25 · 切入和退出计划模式

> 实施核对　只读模式与受控切换已测，缺真实切入、退出及下一回合核对。

**依赖**　04、12、14，有独立 Mode 证据。

**Files:**
- 新增及测试 `src-tauri/src/services/antigravity_control/mode.rs`，修改 `src-tauri/src/services/antigravity_control/mod.rs` 和 `src-tauri/src/remote/antigravity_control/dispatch.rs`。
- 新增 `src/mobile/antigravity/ModePicker.tsx`，接入 `src/mobile/AntigravityDetail.tsx`，测试 `tests/mobile/AntigravityPending.test.tsx`。

**Interfaces:**
- Consumes　`ControlView.currentMode/modes/modeRevision`、状态行 `cycle_mode` 的只读观察。可写选项来自当前 CLI 原生契约。
- Produces　`mode_allowed(idle:bool, expected:&str, actual:&str, options:&[String], chosen:&str) -> bool`。动作 kind 为 mode，使用当前选项值，禁止拼接斜杠命令。

- [x] **Step 1　写失败用例。** 用计划、返回普通模式、原选项消失、忙态、待审批、修订变化和两端近同时选择为例。

```rust
#[test]
fn agy_p4_t25_mode() {
    let options=vec!["normal".into(),"plan".into()];
    assert!(mode_allowed(true,"v1","v1",&options,"plan"));
    assert!(!mode_allowed(true,"v1","v2",&options,"plan"));
    assert!(!mode_allowed(false,"v1","v1",&options,"normal"));
    assert!(!mode_allowed(true,"v1","v1",&options,"auto"));
}
```

- [x] **Step 2　确认失败。** 执行 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t25 -- --test-threads=1`。应命中 `agy_p4_t25` 并因本任务断言未满足或新接口未定义而失败。

- [x] **Step 3　实现最小规则。** 测试中的 normal 是合成枚举。真实界面不硬编码退出模式。仅对原工具列出的可选模式展示选择器，提交前复核原窗、原会话、可输入态和当前修订。不会因为切模式顺带扩大权限。

```rust
fn mode_allowed(idle:bool, expected:&str, actual:&str,
                options:&[String], chosen:&str) -> bool {
    idle && !expected.is_empty() && expected==actual && !chosen.is_empty()
        && options.iter().any(|v|v==chosen)
}
```

- [ ] **Step 4　复跑并核对。** 重跑 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t25 -- --test-threads=1`，须命中目标用例且全部通过。在已授权的隔离 CLI 各切入、退出一次，对照新鲜模式与下一次实际回合。执行 `pnpm exec vitest run tests/mobile/AntigravityPending.test.tsx`。

- [ ] **验收标准**　仅看到状态行时展示只读，不出现可切换假按钮。成功后原生标签与实际模式一致，计划批准数 0，旧修订写入 0。App 不展示切换控件。

### Task 26 · 按计划版本批准执行或退回意见

> 实施核对　版本冲突已测，缺真实批准和退回结果。

**依赖**　23 的对象核验。与 25 的模式变更独立。

**Files:**
- 修改及测试 `src-tauri/src/remote/antigravity_control/pending.rs`、`src/mobile/antigravity/PendingCard.tsx`、`tests/mobile/AntigravityPending.test.tsx`。
- 回归 `src-tauri/src/monitor/antigravity/current.rs:68–142`，不把计划文件存在当作待审。

**Interfaces:**
- Consumes　`Pending.type = 'plan'`，逐项核对 turn、id、revision 和宿主实际列出的决定。
- Produces　`plan_valid(current:bool, accept:bool, feedback:Option<&str>) -> bool`，分别以 acceptPlan、returnPlan 独立授权。

- [x] **Step 1　写失败用例。** 夹具含两版同名计划，普通回复文本、上轮遗留计划、原对象消失和意见为空。

```rust
#[test]
fn agy_p4_t26_plan_version() {
    assert!(plan_valid(true,true,None));
    assert!(plan_valid(true,false,Some("先保留测试")));
    assert!(!plan_valid(false,true,None));
    assert!(!plan_valid(true,false,Some("  ")));
}
```

- [x] **Step 2　确认失败。** 执行 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t26 -- --test-threads=1`。应命中 `agy_p4_t26` 并因本任务断言未满足或新接口未定义而失败。

- [x] **Step 3　实现最小规则。** 先由 same_pending 核对原对象，再验证具体决定及反馈。长计划须能完整阅读或跳转原工具核对。只有能确定计划版本和动作结果时显示相应提交按钮。

```rust
fn plan_valid(current:bool, accept:bool, feedback:Option<&str>) -> bool {
    current && if accept { feedback.is_none() }
        else { feedback.is_some_and(|s| !s.trim().is_empty()) }
}
```

- [ ] **Step 4　复跑并核对。** 重跑 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t26 -- --test-threads=1`，须命中目标用例且全部通过。执行 `pnpm exec vitest run tests/mobile/AntigravityPending.test.tsx`。验证手机看到 v1、桌面已改 v2，旧确认不发送。分别核对执行和退回的原生结果。

- [ ] **验收标准**　按决定分别登记通过。普通聊天成功、进入计划模式、文件生成均不能算批准。过期计划、错回合、另一端已定案零写入。App 不新增计划写入口。

### Task 27 · 停止原回合，保护后继任务和队列

> 实施核对　受控停止与迟到事件已测，停止不自动恢复队首。缺原生终止证明。

**依赖**　10–14、17。只有 Stop 证据成立才能开放。

**Files:**
- 新增及测试 `src-tauri/src/services/antigravity_control/turn.rs`，修改 `src-tauri/src/services/antigravity_control/mod.rs`、`src-tauri/src/remote/antigravity_control/dispatch.rs`。
- 修改 `src/mobile/antigravity/Composer.tsx`，参考 `src/mobile/ComposerPrimaryAction.tsx`。测试 `tests/mobile/AntigravityComposer.test.tsx` 和 `src-tauri/src/remote/server/tests/antigravity_control.rs`。

**Interfaces:**
- Consumes　`ControlView.turn`、phase、当前原生回合和 Stop 准入。
- Produces　`can_stop(requested:&str, current:Option<&str>, running:bool) -> bool`。表单未主动取消、队列未清空、终端和服务不退出。

- [x] **Step 1　写失败用例。** 加入“预览时运行，确认时已完成”“下一回合已开始”“同服务另一个会话在跑”“请求超时”对照。

```rust
#[test]
fn agy_p4_t27_stop() {
    assert!(can_stop("r1",Some("r1"),true));
    assert!(!can_stop("r1",Some("r2"),true));
    assert!(!can_stop("r1",Some("r1"),false));
    assert!(!can_stop("r1",None,true));
}
```

- [x] **Step 2　确认失败。** 执行 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t27 -- --test-threads=1`。应命中 `agy_p4_t27` 并因本任务断言未满足或新接口未定义而失败。

- [x] **Step 3　实现最小规则。** CLI 运行中无文稿且具资格时主按钮才呈现停止。原生端必须能保证只停止核实过的回合。无法绑定到回合或只能杀进程就保持关闭，禁止调用 server stop、结束原进程、发送 Esc 或停止整个共享服务。

```rust
pub(crate) fn can_stop(requested:&str, current:Option<&str>, running:bool) -> bool {
    running && !requested.is_empty() && current==Some(requested)
}
```

- [x] **Step 4　复跑并核对。** 重跑 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t27 -- --test-threads=1`，须命中目标用例且全部通过。执行 `pnpm exec vitest run tests/mobile/AntigravityComposer.test.tsx tests/mobile/ComposerPrimaryAction.test.tsx`。模拟动作后延迟返回的旧结束事件，必须核实原回合的终止原因。

- [ ] **验收标准**　仅选中回合终止一次，其他会话和原队列不变。已空闲、换回合、错主机、无证据平台、App 的停止数 0。终态未知不得自动派下一条。

### Task 28 · 单条插队与明确中断后的派发

> 实施核对　受控队列仅选 B，未证明真实引导或中断后派发。

**依赖**　16–18。中断后投递依赖 27，原生引导独立核验，不要求先停。

**Files:**
- 修改及测试 `src-tauri/src/services/antigravity_control/turn.rs`、`src-tauri/src/services/antigravity_control/queue.rs`、`src-tauri/src/remote/antigravity_control/dispatch.rs`。
- 修改 `src/mobile/antigravity/Outbox.tsx`，测试 `tests/mobile/AntigravityOutbox.test.tsx`。

**Interfaces:**
- Consumes　`ActionRequest` 的 steer 变体、具体未发 itemId、队列修订、当前 turn。
- Produces　`Jump::{Native,AfterStop,Block}`、`jump(queued:bool,native:bool,confirmed_stop:bool,uncertain:bool) -> Jump`。

- [x] **Step 1　写失败用例。** 原生引导已可能提交但未收到结果时，任何补发都应失败。暂停原因、来自动作的许可及目标条目分别保存。

```rust
#[test]
fn agy_p4_t28_one_selected() {
    assert_eq!(jump(true,true,false,false),Jump::Native);
    assert_eq!(jump(true,false,true,false),Jump::AfterStop);
    assert_eq!(jump(true,false,true,true),Jump::Block);
    assert_eq!(jump(false,true,true,false),Jump::Block);
}
```

- [x] **Step 2　确认失败。** 执行 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t28 -- --test-threads=1`。应命中 `agy_p4_t28` 并因本任务断言未满足或新接口未定义而失败。

- [x] **Step 3　实现最小规则。** 仅在未认领且身份未变时冻结选中一条。原生引导可用时，只能走该通道。否则先由用户确认打断，且已正式证明原回合停止，重新核对当前可输入后才发选中项。禁止在原生动作不明时转中断。

```rust
#[derive(Debug,PartialEq,Eq)]
enum Jump { Native, AfterStop, Block }
fn jump(queued:bool,native:bool,confirmed_stop:bool,uncertain:bool) -> Jump {
    if !queued || uncertain { Jump::Block }
    else if native { Jump::Native }
    else if confirmed_stop { Jump::AfterStop }
    else { Jump::Block }
}
```

- [x] **Step 4　复跑并核对。** 重跑 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t28 -- --test-threads=1`，须命中目标用例且全部通过。执行 `pnpm exec vitest run tests/mobile/AntigravityOutbox.test.tsx`。A/B/C 队列明确选 B，模拟停止失败、停止回执丢失、用户取消、桌面已发 B、同时编辑 B。

- [ ] **验收标准**　仅 B 可派发一次，A/C 保留原顺序和暂停，未知或抢占失败时新增派发 0。无已验证路径时不给入口，不能以普通忙时发送或重开会话冒充插队。

## 工作包七　交付与停用

### Task 29 · 停用、撤权、热重启和资源回收

> 实施核对　隔离撤权、旧动作核对和自有客户端回收已测。文件型 SQLite 覆盖持续清退故障、授权换代和附属事务。受控测试中，阻塞线程池已满，配对处理器首次轮询即完成，等待后取消分支未触发。存储持续失败时，销毁页面仍可能丢失本地核对状态。缺双端三档资源复测与强杀对照。

**依赖**　03、11–18，覆盖已接通的 19–28。

**Files:**
- 修改 `src-tauri/src/remote/antigravity_control/runtime.rs`、`src-tauri/src/remote/mod.rs:3594–3690,4034–4070,4346–4410`、`src-tauri/src/services/antigravity_control/transport.rs`、`src-tauri/src/services/antigravity_control/queue.rs`。
- 测试 `src-tauri/src/remote/server/tests/antigravity_control.rs`、`tests/mobile/AntigravityDetail.test.tsx`。实机数据回填 `docs/engineering/evidence/antigravity/功能证据矩阵.md` 的 AG-M 对照。

**Interfaces:**
- Consumes　设备撤权、全局远程停止、工具停用、监听代际变化和任务取消。`DeliveryGuard` 只持有本次创建的临时进程与创建标记。
- Produces　`may_reap(owned:Option<ProcessKey>,current:ProcessKey,primary:bool) -> bool`。`Runtime::close_epoch(&self,epoch:u64)` 取消旧监听派发、清除旧授权、隔离待核对动作。

- [x] **Step 1　写失败用例。** 测试 PID 再利用、服务端重启、用户关闭原终端、多次关闭和关闭后迟到事件。

```rust
#[test]
fn agy_p4_t29_reap() {
    let a=ProcessKey{pid:7,born:21};
    let b=ProcessKey{pid:7,born:22};
    assert!(!may_reap(Some(a.clone()),b,false));
    assert!(!may_reap(Some(a.clone()),a.clone(),true));
    assert!(may_reap(Some(a.clone()),a,false));
}
```

- [x] **Step 2　确认失败。** 执行 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t29 -- --test-threads=1`。应命中 `agy_p4_t29` 并因本任务断言未满足或新接口未定义而失败。

- [x] **Step 3　实现最小规则。** 在释放旧 listener 之前使其不能再认领。待发暂停，已可能提交只读核对。使用创建时持有的句柄回收短时客户端，禁止从 PID 列表猜目标。由 03 的配置恢复逻辑处理设置，保留用户改动。

```rust
fn may_reap(owned:Option<ProcessKey>, current:ProcessKey, primary:bool) -> bool {
    !primary && owned.as_ref()==Some(&current)
}
```

- [ ] **Step 4　复跑并核对。** 重跑 `cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_p4_t29 -- --test-threads=1`，须命中目标用例且全部通过。执行 `pnpm exec vitest run tests/mobile/AntigravityDetail.test.tsx tests/mobile/AntigravityOutbox.test.tsx`。按文末资源场景复测三档历史、只读、投递、最后关窗和原窗切换。

- [ ] **验收标准**　撤权后新增写 0，旧任务不能唤醒新队列，旧预览和待办不可操作。临时客户端最终残留 0，原终端、用户服务及其他工具误关闭 0。记录两平台各自峰值、正式输入耗时、150 秒保留量与未完成项。

### Task 30 · 双端验收、发布口径与整体回归

> 实施核对　禁用路径与公开矩阵已核。移动成品在 Chrome 拦截全部请求，模拟两平台，覆盖中英两语和三种宽度。只读、丢回执、长计划、待办、回合与队列均通过隔离验证。原动作核对 27 项通过，含 3 项旧端兼容。同一可信目标没有写入凭证时，只能手动查询原动作，不能重投。已有会话生产写入仍关闭。前端全量测试覆盖 423 个文件，通过 7,064 项，跳过 5 项，另有 4 项待办。前端综合检查和移动构建通过。本机 Rust 构建与交叉检查不能替代 Windows 原机验证。真实配对、系统强杀和完整停用演练未验。

**依赖**　01–29 的实际结果。某条能力被证实不可用时仍执行关闭状态的负例，不能以此宣布正向通过。

**Files:**
- 测试 `src-tauri/src/remote/server/tests/antigravity_readonly.rs`、`src-tauri/src/remote/server/tests/antigravity_control.rs`、`tests/mobile/AntigravityDetail.test.tsx`、`tests/mobile/AntigravityComposer.test.tsx`、`tests/mobile/AntigravityOutbox.test.tsx`、`tests/mobile/AntigravityAttachments.test.tsx`、`tests/mobile/AntigravityPending.test.tsx`。
- 更新 `docs/engineering/evidence/antigravity/功能证据矩阵.md` 与本计划逐端表。按实际可用功能同步 `docs/product/manual/zh/08-mobile-remote.md`、`docs/product/manual/en/08-mobile-remote.md`、`docs/capabilities.json`、`README.zh-CN.md`、`README.md`。不把未合入能力写成已发布。

**Interfaces:**
- Consumes　各任务签名、真实路由、原生结果、实机编号、公开能力文案。沿用 `/m/api/v1`、当前 CLI 和 App 形态。
- Produces　每项 `(平台, 构建, 形态, 操作, 实际通道, 证据编号, 结论, 剩余限制)` 和命令退出码。通过、受阻、待验、不适用分别填报。

- [ ] **Step 1　查负例。** 禁用所有新增写资格，用配对手机分别访问 App、共享 CLI、独立 CLI 和归档。先验证通用写入口仍拒绝、官方交接仅显式点击、浏览不产生写动作。用以下命令确认有匹配用例。出现任意错目标、重复提交或错误结束其他进程，暂停该能力并回到责任任务。

```bash
cargo test --locked --manifest-path src-tauri/Cargo.toml --lib -- antigravity_readonly antigravity_control --test-threads=1
pnpm exec vitest run tests/mobile/AntigravityDetail.test.tsx tests/mobile/ArchiveDetail.test.tsx tests/mobile/CreateSessionSheet.test.tsx
```

- [x] **Step 2　复核文案与已开能力。** 在上述页面分别跑中文、英文，核对 320、390、1024 像素宽度，长命令、长计划、离线、只读、已受理、待核对和失败提示不能互相冒用。只在实现和验收确有变化时改公开矩阵。先看 `pnpm check:capabilities` 输出，确认确有矩阵差异后才用 `pnpm sync:capabilities`，复查双语生成区，不覆盖其他改动。
- [x] **Step 3　复核移动产物。** 按下列顺序执行前端检查和构建。构建前确认本批前端改动完整，不启动日常开发应用。

```bash
pnpm test
pnpm check
pnpm build:mobile
node -e "require('node:fs').accessSync('dist-mobile/mobile.html')"
```

原检查误指 `dist-mobile/index.html`，实测因文件不存在而失败。移动构建和远程服务实际使用 `dist-mobile/mobile.html`，该入口及引用资源检查通过，两次构建的 8 个文件指纹均一致。

- [ ] **Step 4　复跑 Rust。** 在同一影子环境逐条执行。macOS 交叉编译使用仓库 CI 的 GNU 目标。Windows 实机在原生工具链再跑库、监听器和完整用例。若功能采用新的条件编译分支，额外核对该分支开关关闭和开启两套构建。

```bash
cargo test --locked --manifest-path src-tauri/Cargo.toml --lib agy_
cargo test --locked --manifest-path src-tauri/Cargo.toml --bin tuvis-hook-listener --features hook-listener
cargo test --locked --manifest-path src-tauri/Cargo.toml
cargo test --locked --manifest-path src-tauri/Cargo.toml --features marker-helper,opencode-coordinator-tests -j 2
cargo check --locked --manifest-path src-tauri/Cargo.toml --target x86_64-pc-windows-gnu --all-targets --features marker-helper
git diff --check
git status --short -uall
```

- [ ] **Step 5　逐行跑下表。** 每次只改一个条件。记录主机平台、工具构建、客户端形态、回合与对象匿名编号、派发数、正式效果数、错误目标变更数、重投数和证据落点。每个已开放操作至少覆盖目标有效、对象失效、并发处理和断线丢回执。没有能力时，验证服务端拒绝和只读体验并注明缺口。
- [ ] **Step 6　停用演练与交接。** 恢复原有共享设置，禁用对应平台的操作资格，核对不再创建客户端、原服务仍由用户持有、未交付消息保持可核对、其他工具继续工作。核对测试资源归属后仅移除本轮临时资料。留下阶段差异和复审结论，不自行发布。

- [ ] **验收标准**　全量命令退出 0，定向过滤命中非零，移动端为本次构建。逐端产品正例必须来自真实配对手机与原宿主。任一必选项缺失时在交付报告中保留该阻断，不能勾选对应功能或宣称 P4 全量完成。可选卡片可写明本期不支持，不伪造通过。

## 逐端验收与交付记录

下表一一对应[分端设计中的 19 行](../specs/2026-12-19-antigravity-remote-options.md#逐端验收)。任务 09 的 D21 另按[原检查单](../acceptance/2026-12-19-antigravity-p3-p4a-manual-checklist.md)执行。每个格子只对本平台勾选，通过时追加脱敏证据编号。App 可选能力与 CLI 同名操作不能互相代签。

| 编号 | 原场景 | 任务 | 验收动作和判据 | macOS | Windows |
| --- | --- | --- | --- | :---: | :---: |
| V01 | App 实例切换 | 08 | 绑定 A、改绑 B、重启 B。旧入口失效，能直达哪一级只标哪一级 | ☐ 待验双实例换绑与重启 | ☐ 未做原机验证 |
| V02 | 官方端操作 | 08、21 | 以同一测试账号按项查看原站能力。回到兔维斯仍在原卡，原站结果不冒充本地动作成功 | ☐ 待验官网登录及逐项操作 | ☐ 未做原机验证 |
| V03 | 手开 CLI 两终端 | 02、04–06、08 | 同项目 A/B 分别开启和关闭官方远控。关 A 不影响 B，链接与原会话一致 | ☐ 待验双窗官方链接开闭 | ☐ 未做原机验证 |
| V04 | 共享服务与分离 | 02–06、10 | 裸启动、attach 有无服务、auto-start、显式独立和已有守护服务分列。比较窗口退出前后实际执行者及换代绑定 | ☐ 待验全启动形态与守护服务 | ☐ 未做原机验证 |
| V05 | 兔维斯中途启动及重启 | 03–07、29 | 先开用户窗口再启动兔维斯。使用自定义状态行、缺 ID 和旧代帧做负例，旧授权复用 0 次 | ☐ 待验中途启动与重启 | ☐ 未做原机验证 |
| V06 | 同服务定向文本 | 10–15 | 手机向 A 发，B 未变，交换再发。原窗自动显示，目标每次正式新增 1 条，额外会话和业务卡 0 张 | ☐ 待验真实手机定向投递 | ☐ 未做原机验证 |
| V07 | 派发时换代 | 10–14、29 | 在检查与交付之间换服务或会话。旧代、错目标及撤权后新派发为 0。同文、双击和丢回执不自动重投 | ☐ 待验派发瞬间换代 | ☐ 未做原机验证 |
| V08 | 活动正文与恢复读取 | 07、09 | 同 ID 跨端、半行、已有旧归档和断流。末页内容完整、无跨根数据、切换后无旧预览，历史保持只读 | ☐ 待验手机断流与恢复 | ☐ 未做原机验证 |
| V09 | 忙时排队与暂停 | 16、17 | 连入两条，暂停再加一条。暂停期间 0 次自动派发，每个自然结束的回合最多触发 1 条 | ☐ 待验真实忙态接力 | ☐ 未做原机验证 |
| V10 | 撤回与取回编辑 | 18 | 取回与派发同时发生，只有一个赢家。完整原文、附件和既有草稿受保护，未确认发送 0 次 | ☐ 待验真实取回竞争 | ☐ 未做原机验证 |
| V11 | 路径附件 | 19、20 | 测单图、单文件、混合、纯附件、中文空格路径和同名。原工具能读出文件内唯一内容，每项仅引用一次 | ☐ 待验原工具读取四类附件 | ☐ 未做原机验证 |
| V12 | 附件失效 | 19、20 | 排队后替换、删除、过期、换目录或换设备。越权写和残缺投递均为 0，草稿可纠正 | ☐ 待验真实排队后文件失效 | ☐ 未做原机验证 |
| V13 | CLI 审批和题卡 | 23、24 | 分别核对原请求一次允许、拒绝、单选、多选和自由文本。桌面先答后手机新增决定 0 次 | ☐ 待验原请求决定及题组 | ☐ 未做原机验证 |
| V14 | 计划模式与审核 | 25、26 | 进入与退出分别读回。切模式触发审批 0 次。批准和反馈按原计划版本，旧版不能作用新版 | ☐ 待验真实切换与版本决定 | ☐ 未做原机验证 |
| V15 | 停止与插队 | 27、28 | 新回合不被旧停止波及。只投选中条目，停止结果未知时后续派发 0，其他窗口和剩余队列不变 | ☐ 待验原回合停止和指定插队 | ☐ 未做原机验证 |
| V16 | App 简短回复 | 21、22 | 真实手机交替回复 App 两条原对话。原生消息各新增 1 次，错发、复制会话和额外 App 均为 0 | ☐ 待验同一 App 两对话手机回复 | ☐ 未做原机验证 |
| V17 | App 忙时与官方交接 | 08、22 | 草稿留在手机，原站自行处理。外跳触发的自动发送、排队、终止和草稿提交均为 0 | ☐ 待验忙态外跳与草稿 | ☐ 未做原机验证 |
| V18 | App 审批和题卡（可选） | 21、23、24 | 各自核实对象和正式决定，缺失时只读。缺一项就在该平台记录具体未支持的题型或决定 | ☐ 待验原生审批和各题型 | ☐ 未做原机验证 |
| V19 | 断网、锁屏、升级、撤权 | 10–14、17、29、30 | 在准备、提交和回读三处分别中断。保留原动作，撤权后新增派发 0，恢复后重投 0，无秘密入日志 | ☐ 待验三阶段断线与撤权 | ☐ 未做原机验证 |

### 性能和关闭对照

按[AG-M01–05 和脱敏样本](../evidence/antigravity/功能证据矩阵.md#b18-进程内存与发送时延2026-12-20)记录同一终端下的独立模式、共享空闲、只读附着、一次发送和三次连续发送。样本需注明平台、版本、首轮输入规模、轮数及是否有工具调用。按同一时点合计原窗口、共享服务和临时端，不能把三个各自的最大值相加。分别记录提交前基线、峰值增量、正式输入可见时间、临时端退出时间与最后一次回复后 5/30/90/150 秒的保留量。Windows 另标使用的原生计量口径。

macOS 1.6.1 的 9 次发送中位峰值增量约 171 MiB，正式输入可见约 3.19 秒。这些是对照，不能推成跨版本硬上限。必须核对临时客户端无常驻、验证阶段每主机同时运行不超过一个自有投递客户端、每个动作最多提交一次，停用后不再创建。观察到异常增长，先补一次相同历史量的只读对照，解释与已知基线的差异后再评审。

### 证据、停步与恢复

- 只记录测试编号、平台、构建、操作、相对时间、候选数量、核验结论、是否有原生关联、落账数及重试数。实机结果与夹具分栏。失败不能用原始正文、完整 SID、主机路径、账户或授权链接做报告示例。
- 任一错误目标、非预期权限变化、重复写入或无法归属的客户端，先关闭对应操作和入队资格，再停止旧派发器，已认领项保留核对。暂停未发项，仅清理经身份复核的自有进程。回归 01、09、14、29，确认只读功能和 D21 没被一并关掉。
- 迭代到新版本时复查受影响的程序签名、启动参数、状态帧、真实对端、操作词表和结果判据。未变化且仍有完整证据的能力不因版本号单独失效。证据不足的单项保留只读，其他路径独立交付。
