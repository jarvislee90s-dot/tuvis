# Antigravity P2 双平台隔离实机人工验收清单

更新于 2026-12-19 · [P2 实施计划](../plans/2026-12-19-antigravity-p2.md) · [功能证据矩阵（S01–S11）](../evidence/antigravity/功能证据矩阵.md#p2-会话三色灯和通知) · [交付进度 #225](https://github.com/jarvislee90s-dot/tuvis/issues/225)

> **纪律声明**：本清单所有实机项默认保持未勾选 `☐`。自动化单元测试与交叉编译检查**不能**替代 macOS / Windows 真实宿主实机验收。验收时必须使用**全隔离测试根**（独立 `HOME` / 测试项目 / 合成会话 / 影子 `TUVIS_HOME`），**绝不**触碰日常 `~/.gemini` 或 `~/.tuvis` 真实配置与真实账本。

## 一、隔离环境准备

- ☐ **MAC-ENV**：确认 macOS 测试机已安装 Antigravity Desktop App 2.x 与 `agy` CLI，准备独立测试目录与隔离 `TUVIS_HOME`。
- ☐ **WIN-ENV**：确认 Windows 测试机已安装 Antigravity Desktop App 2.x 与 `agy` CLI，准备独立测试目录（另备一个含空格与中文的测试路径用于 S11 自检）与隔离 `TUVIS_HOME`。
- ☐ **BASELINE**：记录两端 `App` 版本、`agy --version`、`~/.gemini/config/hooks.json` 与 `~/.gemini/antigravity-cli/settings.json` 验收前 SHA-256 指纹。

## 二、进程发现、双端分卡与扫描预算（S01、S02）

- ☐ **MAC-S01 / WIN-S01**：同项目目录同时打开 App 会话与手开 `agy` TUI，看板必须分别显示为 `Antigravity APP` 与 `Antigravity CLI` 两张独立卡片，不合并、不出现 Helper/Renderer/Updater/短命 `agy usage` 幽灵卡。
- ☐ **MAC-S01-16 / WIN-S01-16**：确认双根摘要库 `~/.gemini/antigravity/conversation_summaries.db` 与 `~/.gemini/antigravity-cli/conversation_summaries.db` 并存历史会话时，不批量上板未关联活宿主的历史条目。
- ☐ **MAC-S02-KILL / WIN-S02-KILL**：强杀运行中宿主（制造缺失 `Stop` 且摘要库残留 `idle`），确认活动卡立即撤下、不产生完成通知，重启后不因迟到旧事件复活旧卡。
- ☐ **M4-TRANSCRIPT**：让已确认的会话缺标题或目录，核对按根 ID 直达 `brain/<id>/.system_generated/logs/transcript.jsonl` 的首部补全。重复扫描复用 `SessionFileScan` 的修改时间和大小缓存。超窗且未命中缓存时不打开，身份冲突时不借用元数据。
- ☐ **MAC-KEEP / WIN-KEEP**：先让同代 App 会话运行亮黄，再正常结束。对照 121 秒、10 分钟和 24 小时边界，确认原卡仍在，正常完成亮绿，未读和完成通知只出现一次。超过 24 小时无有效新活动、手动收起或宿主退出时撤卡。保持原宿主存活并单独重启兔维斯，核对有同代近期摘要的已见空闲卡恢复。首拍摘要库暂不可用时先不展示，下一拍可用时再核实。改 PID 或启动时间后不得复用。
- ☐ **MAC-MULTI / WIN-MULTI**：第二个终端启动后回到第一个会话，核对唯一已见绑定未被新窗口抢走。测试明确状态行代际指向较早的活宿主，以及没有可靠归属时不猜目标。同秒启动两个同形态宿主，核对已识别的 PID 不因枚举顺序或新进程号变化而改绑。

## 三、Hook 观察器与 CLI `statusLine` 共存（S03、S04、S11）

- ☐ **MAC-S03 / WIN-S03**：通过设置页「信号健康度」安全安装 Antigravity 观察器，确认 `~/.gemini/config/hooks.json` 仅注册 `SessionStart`、`PreInvocation`、`PostInvocation`、`Stop`、`PostToolUse`（`PostToolUse` 为 `matcher` + `hooks` 嵌套结构），**绝不含 `PreToolUse`（H3）**；重复点击安装不产生重复条目（防 8→16）。
- ☐ **MAC-S04 / WIN-S04**：验证 `tuvis-hook-listener` 触发后保持 **exit 0 + 零 stdout + 零 stderr**，不记录提示词/参数/结果正文，不改变原有权限决定。
- ☐ **MAC-S11 / WIN-S11**：在无自定义 `statusLine` 时验证 `stack_with_default: true` 共存；在预置第三方 `statusLine` 时确认 UI 与后端均**不覆盖**用户原有配置且给予明确提示；在 Windows 路径含空格/引号/中文时确认自检拒绝并提示具体原因。
- ☐ **MAC-HEALTH-BADJSON / WIN-HEALTH-BADJSON**：将测试隔离目录 `hooks.json` 改为非法 JSON，确认设置页展示损坏状态、无覆盖按钮、原文件保持不变。

- ☐ **DEV-HELPER**：在单独测试账号及隔离根中执行 `pnpm tauri:dev`，确认构建日志出现 `--bin tuvis-hook-listener --features hook-listener`。核对目标副本与构建产物一致。非 Windows 首装无 `.exe`，Windows 使用 `.exe`。不要在日常账号重复此实验。
- ☐ **MAC-EVENT / WIN-EVENT**：确认实机 `hookEventName` 五种事件能更新 `ag-app-<id>.json` / `ag-cli-<id>.json`，同 ID 不互相覆盖，状态行保留独立文件。验证覆盖旧副本后新会话有事件，无提示词、工具参数、结果和错误正文。

## 四、组合三色灯判态与子任务并发（S05–S09）

- ☐ **MAC-S05 / WIN-S05**：正常问答（`SessionStart` → `PreInvocation` → `PostInvocation`）保持黄灯，不提前转绿。
- ☐ **MAC-S06 / WIN-S06**：Windows TUI 自然确认（`tool_use` + `tool_confirmation_pending=true`）亮红灯，解除后恢复黄/绿；记录 Mac CLI 自然审批样本（若当前版本可复现）。
- ☐ **MAC-S07 / WIN-S07**：TUI 无确认标志的 `tool_use` / 提问不凭单一 `tool_use` 猜问答类型，不误发具体提问提醒。
- ☐ **MAC-S08-CLI / WIN-S08-CLI**：两端 TUI 触发计划审核，确认 `Stop` 后约 0.3–0.5s 短过渡窗内不立即报绿，命中 `reviewing` + `cycle_mode=plan` 判红；旧产物仍在但普通结束时判绿。
- ☐ **MAC-S08-APP / WIN-S08-APP**：普通回答结束亮绿并按稳定窗提醒。对照计划待审的 Proceed、等待批准及等待回答，核对明确待办亮红，未批准前不报完成。若宿主仍仅给 `IDLE/0` 或 `RUNNING/1`，记录对照和漏报。
- ☐ **WIN-S09**：Windows TUI 主 `idle` + 子 `running`（`Stop(false)` → 子 `Stop(true)` → 主 `Stop(true)`），确认子忙期间主卡保持黄灯，子主均停才转绿，缺失 `task_count` 不补零。如出现多层子任务，核对只在主卡聚合，旧版子 Hook 未带根 ID 时仍按同端完整父链归根。已知是子任务但父链暂缺或成环时，不以子会话独立留板或下发正文。

## 五、P2.3 六组提醒回放验收（S10）

- ☐ **R1 同一 `pendingObjectId` 重复上报 + 聚焦窗口**：红灯仅提醒一次，聚焦不清除待办，解除后按剩余执行状态转黄/绿。
- ☐ **R2 A 解决后立即出现不同 `pendingObjectId` 的 B（灯色仍红未变）**：B 必须重新提醒一次（不被 5s 同色去重压掉）。
- ☐ **R3 长编译零 Token 无未决对象**：保持黄灯，审批提醒 0 次。
- ☐ **R4 主待答、子任务停止**：保持主卡红灯，不触发主卡完成通知。
- ☐ **R5 `Stop` 后自动续跑再正式空闲**：续跑期零完成通知，稳定 3s 转绿后至多提醒一次。
- ☐ **R6 异常与待核对**：取消、失败、预算耗尽或异常中断亮红，显示对应原因，不播放完成音。证据缺失或冲突时不标已完成，桌宠和清除已完成均不误判。

- ☐ **MOBILE-STATUS**：检查完整卡、紧凑卡、详情与工作区顶栏的形态、灰灯和运行黄灯。未知图标使用通用图形。对照先收 SSE 后收全量和相反顺序，未知不响，后续真实待审不漏报。移动端使用本轮重编的 `dist-mobile`。
- ☐ **NO-HOOK**：同端活动摘要提供 RUNNING 或 not_fully_idle 时亮黄。两库镜像却缺端别依据时不靠库目录重复出卡。正常已见 App 转为空闲后亮绿，CLI 缺少有效空闲信号时不触发完成提醒。
- ☐ **BODY**：已有标题及目录仍能显示最新用户消息或助手回复。依次加入工具步骤、隐藏思考、半行、旧消息修订与重复消息 ID，核对卡片预览和手机正文的最新可见内容一致。
- ☐ **CHILD**：主会话空闲、子任务待审或失败时，主卡应显示子任务来源和红灯。子任务解除后重新核对主回合。验证两次扫描之间快速失败、取消也能被识别。

## 六、状态跃迁延迟与误报统计记录表

| 平台 | 形态 | 场景 | 宿主变化 → 卡片更新延迟 | 卡片更新 → 提醒延迟 | 误红 | 漏红 | 误绿 | 备注 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| macOS | App 2.x | 正常问答 / 计划待审 / 强杀 | `待填` | `待填` | `待填` | `待填` | `待填` | `☐` |
| macOS | 手开 `agy` TUI | 问答 / 静默 8s / 计划审核 | `待填` | `待填` | `待填` | `待填` | `待填` | `☐` |
| Windows | App 2.x | 正常问答 / 计划待审 / 强杀 | `待填` | `待填` | `待填` | `待填` | `待填` | `☐` |
| Windows | 手开 `agy` TUI | 自然确认 / 计划审核 / 子任务并发 | `待填` | `待填` | `待填` | `待填` | `待填` | `☐` |

## 七、收尾核对

- ☐ **CLEANUP**：清理全部隔离测试进程与临时测试根。
- ☐ **FINGERPRINT**：核对日常 `~/.gemini` 与 `~/.tuvis` 关键文件 SHA-256 指纹与验收前完全一致。
- ☐ **MATRIX**：按实测事实更新 [功能证据矩阵](../evidence/antigravity/功能证据矩阵.md)（S01–S11）；仅在另行授权后勾选 `#225` P2 完成项。
