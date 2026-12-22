// 会话类型定义 — 与 Rust Session 结构（camelCase 序列化）对应

export type AgentType =
  | "claude"
  | "codex"
  | "opencode"
  | "openclaw"
  | "kimi"
  | "workbuddy"
  | "zcode"
  | "dsh"
  | "antigravity";

export type SessionStatus =
  "waiting" | "processing" | "thinking" | "compacting" | "idle" | "finished";

export type ProcessForm = "cli" | "app";

export interface Session {
  id: string;
  agentType: AgentType;
  projectName: string;
  projectPath: string;
  title: string | null;
  gitBranch: string | null;
  githubUrl: string | null;
  status: SessionStatus;
  lastMessage: string | null;
  lastMessageRole: string | null;
  /** lastMessage 是否为「子 agent 回报」触发（观察台 §四 提醒开关判定信号；
   *  后端判据层打标，claude 专属、其余工具恒 false = 未区分） */
  lastMessageSubagentReport: boolean;
  /** 「本次状态由子 agent 活动引发」打标（终审发现 C / 决策 4）：活跃子 agent 在场
   *  ∧ 最新 hook 事件 ∈ PostToolUse 族 ∧ < 30s TTL。后端判定、前端只消费布尔，
   *  永不匹配文案；桌面/移动通知入口按该字段默认静默 */
  flapFromSubagentActivity: boolean;
  lastActivityAt: string;
  pid: number;
  cpuUsage: number;
  activeSubagentCount: number;
  form: ProcessForm;
  jumpSupported: boolean;
  /** 未读标记（W4）：绿色已完成且用户未查看的持久未读卡（APP 类专用） */
  unread: boolean;
  /** 未读池首次转绿时间（epoch ms）；通知新鲜度用它，不用业务 lastActivityAt */
  unreadTurnedGreenAtMs?: number | null;
  /** DSH 实例归属（H04，仅 DSH 用）：卡片归属的稳定实例 ID。多宿主/多实例时
   * 同名会话不串，DSH 卡片/缓存身份不得只以原生 sessionId 去重；归属不可证或
   * 其他工具时该键缺席（后端 skip_serializing_if） */
  dshInstanceId?: string;
  /** DSH 会话头确认的子 Agent 状态，未知时缺席。 */
  dshSubagent?: boolean;
  /** 未决交互对象 ID（如 Antigravity 的审批/确认对象）；同红灯下新对象必须重新提醒 */
  pendingObjectId?: string;
  /** 状态不确定标记（如 Mac App 无法排除计划待审）；true 时禁止发完成声音/系统通知 */
  statusUncertain?: boolean;
  /** 判态原因短代码（诊断/日志用） */
  statusReason?: string;
  /** Windows OpenCode 窗口代际标识，不是写授权。同 SID/同 PID 换代也会变化。 */
  windowIdentity?: string;
  /** Windows OpenCode 进程创建时刻（FILETIME，100ns）；裸扫描行也携带，用于 pid 复用分流。 */
  windowCreation?: number;
  /** Windows 进程代际的无损十进制标识；不作为授权凭据。 */
  windowCreationKey?: string;
}

export interface SessionsResponse {
  sessions: Session[];
  totalCount: number;
  waitingCount: number;
  /** C04：快照/REST 的可信主机身份（`/host` 同源稳定 hostId）。
   *  - 缺席（旧载荷）：仅作展示兼容，绝不驱动写操作；
   *  - null：身份明确不可得 → 消费侧 fail-closed（不接纳为当前主机数据）；
   *  - 字符串：必须与已确认 hostId 相等才可消费。 */
  hostId?: string | null;
  /** 同一服务进程内的扫描发布版本；旧主机可缺省。 */
  version?: number;
  bootId?: string;
}

/** 状态跃迁事件（SSE `transition` 帧的 data 载荷，M3 Task 6）— 与 Rust
 * `remote::watcher::TransitionEvent`（camelCase 序列化）逐字段对应。
 * 语义：**只含边沿**（watcher 是唯一去重点，铁律 4），消费者收到一条即处理一条，
 * 不得在客户端再做 diff/去重。key 口径同后端 diff：id 只在工具内唯一，
 * 跨工具可撞 id，故唯一键必须取 (agentType, sessionId) 二元组 */
export interface TransitionEvent {
  /** 目标快照中的判态信息；旧事件缺席时不得继承上个待办的原因或身份。 */
  statusReason?: string;
  pendingObjectId?: string;
  statusUncertain?: boolean;
  sessionId: string;
  agentType: AgentType;
  /** 变化前的状态（wire 字符串，与 Session.status 同一联合） */
  from: SessionStatus;
  /** 变化后的状态 */
  to: SessionStatus;
  projectName: string;
  /** 变化时刻该会话的最新消息预览（可为 null：无消息） */
  lastMessage: string | null;
  /** 「跃迁由子 agent 活动引发」打标（T4 F2b / 决策 4，取 curr 会话同名会话字段）：
   *  移动端横幅/提示音/振动入口按本字段默认静默 */
  flapFromSubagentActivity: boolean;
  /** DSH 实例归属（H04 审查 I4②）：取 curr 会话的 dshInstanceId——多实例下
   * 同名/同 ID 会话的跃迁不串；非 DSH / 未核验时该键缺席 */
  dshInstanceId?: string;
  /** 跃迁所属进程 pid（扫描行产生时捕获；旧事件不重查）。 */
  pid?: number;
  /** 事件产生时冻结的窗口进程创建时刻（Windows FILETIME，100ns）。
   *  仅 OpenCode 提供；消费侧只按 (SID, pid, windowCreation) 判代际。 */
  windowCreation?: number;
  /** 与快照一致的无损 Windows 进程代际标识。 */
  windowCreationKey?: string;
  /** 跃迁对应的扫描快照版本；旧主机可缺省。 */
  snapshotVersion?: number;
  /** 服务进程身份，仅用于版本作用域。 */
  bootId?: string;
  /** 事件产生时刻（服务端毫秒时间戳） */
  ts: number;
  /** 产生该跃迁的扫描启动纪元（`scan_bus::Snapshot.epoch`，F01 服务端注入队列
   *  闸门的新旧判据；前端可忽略/用于诊断排序，0 = 无纪元信息） */
  scanEpoch: number;
  sourcePid?: number;
  /** C04：跃迁帧的可信主机身份，语义同 [`SessionsResponse.hostId`]。 */
  hostId?: string | null;
}
