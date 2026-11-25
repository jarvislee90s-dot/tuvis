// 消息折叠共享纯函数（2026-09-20 归档详情对齐批从 SessionDetail 迁出）：
// 活会话与归档详情共用同一套折叠摘要文案与可折叠判定，防两处漂移。
// 只放组件外纯函数——折叠状态（expandedOverride Map）仍归各页面自持。
// M5 文案双语化（Task 7）：折叠摘要经 mobile.fold.* 键渲染期现取（中英随语言切换）。
import i18n from "@/i18n";

/** 过程消息 kind：恒为可折叠对象（活会话运行中折叠语义的 wire 子集） */
export function isProcessKind(kind: string): boolean {
  return kind === "thinking" || kind === "tool-call" || kind === "tool-result";
}

/** 折叠行的摘要标签（只读 kind/toolName；T16 的 TurnActivityGroup 也复用） */
export function collapsedLabel(m: { kind: string; toolName?: string | null }): string {
  switch (m.kind) {
    case "thinking":
      return i18n.t("mobile.fold.thinking");
    case "tool-call":
      return m.toolName
        ? i18n.t("mobile.fold.toolCall", { tool: m.toolName })
        : i18n.t("mobile.fold.toolCallPlain");
    case "tool-result":
      return i18n.t("mobile.fold.toolResult");
    case "assistant":
      return i18n.t("mobile.fold.earlierReplies");
    case "plan":
      // 防御位：plan 一等卡片不可折叠（isToggleable/isCollapsed 恒展开），正常不渲染此头
      // （2026-09-23 main 侧批次丁/戊计划卡合入时移植，保持与活会话页同源）
      return i18n.t("mobile.fold.plan");
    default:
      return i18n.t("mobile.fold.collapsed");
  }
}

// ===== T16：外层工作段投影（纯函数，与 React / 状态无关） =====
//
// 边界（T15 取证结论 + spec §4）：
// - 只消费既有消息字段：seq/role/kind/ts/toolName，以及来源已下发时的可选
//   turnId/turnStatus（T15 的 Codex Desktop 兼容投影）。不读颜色、不用时间猜回合。
// - 只有**已知执行类**（thinking / tool-call / tool-result）才可能进入外层折叠；
//   用户、计划、正文、审批/问答/未知类别一律直接可见，并切断执行段。
// - 连续执行条目必须整段共享同一个非空 turnId，且该回合在可见窗口中的首条是
//   user（回合起点），才折叠。缺身份/混身份/窗口从回合中间开始 → 整段降级为
//   逐条消息，保持原顺序与逐工具折叠（不猜）。
// - 终态只做白名单：completed / failed / interrupted / cancelled / inProgress
//   原样识别；以同回合**可见窗口内最新一条消息**的 turnStatus 为权威（旧缓存
//   inProgress 不压过新 failed）；最新缺值/未知 → null（不回溯旧值、不猜）。
// - 时长只接受调用方显式提供的可靠值；绝不按 ts 或当前时间推算，缺失即省略。
//
// 状态键（Task 16 决策）：sessionId + turnId + 段序号；内层条目 = 段键 + 条目序号。
// 不使用 seq（翻页会重排），也不用文本/长度等启发式冒充身份。

/** 外层投影可消费的最小消息形状（结构兼容 SessionMessage）。 */
export interface TurnActivityMessage {
  seq: number;
  role: string;
  kind: string;
  ts: number | null;
  toolName?: string | null;
  /** 来源提供的稳定回合身份；缺失 = 无法归属。 */
  turnId?: string | null;
  /** 来源提供的原始回合状态标量；消费方按白名单解释。 */
  turnStatus?: string | null;
  /** wire 默认折叠标记（thinking/tool-call 恒折叠）；投影不消费，组件内层默认用。 */
  collapsed?: boolean;
}

/** 原样识别的回合状态白名单（不映射成功/失败语义）。 */
export type TurnActivityStatus =
  "inProgress" | "completed" | "failed" | "interrupted" | "cancelled";

/** 必须保持在折叠之外可见的阻断类终态。 */
export type TurnActivityBlockedStatus = Extract<
  TurnActivityStatus,
  "failed" | "interrupted" | "cancelled"
>;

const TURN_ACTIVITY_STATUS_SET: ReadonlySet<string> = new Set<TurnActivityStatus>([
  "inProgress",
  "completed",
  "failed",
  "interrupted",
  "cancelled",
]);

/** 执行段内的计数：每项都指明统计对象，不提供裸总数。 */
export interface TurnActivityCounts {
  toolCalls: number;
  toolResults: number;
  thinking: number;
}

/** 可见但不可进入外层的消息（用户/计划/正文/审批占位/身份不可靠的逐条工具）。 */
export interface TurnActivityMessageRow<M extends TurnActivityMessage> {
  type: "message";
  /** 状态键：有回合身份时 = sessionId+turnId+seq；否则回退到 sessionId+seq。 */
  key: string;
  message: M;
  /** true = 该条按现有逐工具折叠渲染（外层身份不可用时的降级）。 */
  perToolFold: boolean;
}

/** 一段可外层收起的执行活动（同一回合内连续的执行类消息）。 */
export interface TurnActivitySegmentRow<M extends TurnActivityMessage> {
  type: "segment";
  /** 稳定段键：sessionId + turnId + 段序号，翻页/刷新不变。 */
  key: string;
  sessionId: string;
  turnId: string;
  /** 1 起，仅统计本回合在可见窗口内成功投影的执行段。 */
  segmentIndex: number;
  messages: readonly M[];
  /** 白名单终态；以同回合最新可见消息为权威；最新缺值/未知 → null。 */
  status: TurnActivityStatus | null;
  /** 调用方显式提供的可靠时长；缺失/非法 → null（绝不用当前时间补）。 */
  durationMs: number | null;
  /** 该回合在可见窗口内的最后一个执行段：回合级时长只在它上面展示一次。 */
  isLastSegmentOfTurn: boolean;
  counts: TurnActivityCounts;
}

/** 阻断类终态行：放在该回合第一条可见行之前，折叠收起时也必须可见。 */
export interface TurnActivityStatusRow {
  type: "status";
  key: string;
  turnId: string;
  status: TurnActivityBlockedStatus;
}

export type TurnActivityRow<M extends TurnActivityMessage> =
  TurnActivityMessageRow<M> | TurnActivitySegmentRow<M> | TurnActivityStatusRow;

/** 可靠时长来源：显式按回合提供；Map（或任何带 get 的只读映射）或普通对象均可。 */
export interface TurnActivityDurationLookup {
  get(turnId: string): number | null | undefined;
}

export type TurnActivityDurationSource =
  TurnActivityDurationLookup | Readonly<Record<string, number | null | undefined>>;

export interface TurnActivityProjectionOptions {
  durationByTurn?: TurnActivityDurationSource;
}

export interface TurnActivityProjection<M extends TurnActivityMessage> {
  sessionId: string;
  rows: readonly TurnActivityRow<M>[];
  hasSegments: boolean;
}

const TURN_ACTIVITY_KEY_SEP = "\u0001";

/** 外层段状态键。身份三要素缺一不可；调用方不得用 seq/颜色/时间替代。 */
export function turnActivitySegmentKey(
  sessionId: string,
  turnId: string,
  segmentIndex: number
): string {
  return `${sessionId}${TURN_ACTIVITY_KEY_SEP}turn:${turnId}${TURN_ACTIVITY_KEY_SEP}segment:${segmentIndex}`;
}

/** 内层工具条目状态键（段键 + 条目在该段内的序号）。 */
export function turnActivityEntryKey(segmentKey: string, entryIndex: number): string {
  return `${segmentKey}${TURN_ACTIVITY_KEY_SEP}entry:${entryIndex}`;
}

function nonEmptyString(value: unknown): string | null {
  if (typeof value !== "string") return null;
  const trimmed = value.trim();
  return trimmed === "" ? null : trimmed;
}

function turnIdOf(message: TurnActivityMessage): string | null {
  return nonEmptyString(message.turnId);
}

/** 单条消息的状态 → 白名单值 / unknown（非法非空值）/ null（缺值）。 */
function turnStatusOf(message: TurnActivityMessage): TurnActivityStatus | "unknown" | null {
  const raw = nonEmptyString(message.turnStatus);
  if (raw === null) return null;
  return TURN_ACTIVITY_STATUS_SET.has(raw) ? (raw as TurnActivityStatus) : "unknown";
}

/** 每个 turnId 在可见窗口中的首条位置、是否以 user 开头、以及最新终态。 */
interface TurnInfo {
  firstIndex: number;
  anchored: boolean;
  status: TurnActivityStatus | null;
}

/**
 * 按 turnId 汇总可见消息（允许其他回合/子代理条目穿插）。
 *
 * 终态新鲜度规则（T16 修复轮 1）：输入序是旧 → 新；同一 turnId 的**最后一条**
 * 消息是该回合最新投影，其 `turnStatus` 为权威值。不得让更早缓存的
 * `inProgress` 压过更新的 `failed` / `interrupted` / `cancelled`；反之若最新消息
 * 是 `inProgress`，也不因为更早的失败值而报阻断。最新消息缺值/未知 → null
 * （不回溯旧值、不声称 completed；宁可省略阻断行也不误报）。
 */
function deriveTurnInfo<M extends TurnActivityMessage>(
  messages: readonly M[]
): Map<string, TurnInfo> {
  const indicesByTurn = new Map<string, number[]>();
  const turnOrder: string[] = [];
  messages.forEach((message, index) => {
    const turnId = turnIdOf(message);
    if (turnId === null) return;
    const existing = indicesByTurn.get(turnId);
    if (existing) {
      existing.push(index);
    } else {
      indicesByTurn.set(turnId, [index]);
      turnOrder.push(turnId);
    }
  });

  const info = new Map<string, TurnInfo>();
  for (const turnId of turnOrder) {
    const indices = indicesByTurn.get(turnId) ?? [];
    const firstIndex = indices[0] ?? 0;
    const newestIndex = indices[indices.length - 1] ?? 0;
    // 只认最新一条的状态：旧缓存可能滞后，不能覆盖更新的事实。
    const newestStatus = turnStatusOf(messages[newestIndex]);
    const status = newestStatus === null || newestStatus === "unknown" ? null : newestStatus;
    info.set(turnId, {
      firstIndex,
      anchored: messages[firstIndex]?.kind === "user",
      status,
    });
  }
  return info;
}

/** 连续执行条目整段共享同一个 turnId 才返回该身份；混入空/异身份 → null。 */
function consistentRunTurnId<M extends TurnActivityMessage>(run: readonly M[]): string | null {
  const first = run.length > 0 ? turnIdOf(run[0]) : null;
  if (first === null) return null;
  for (const message of run) {
    if (turnIdOf(message) !== first) return null;
  }
  return first;
}

function countActivity<M extends TurnActivityMessage>(run: readonly M[]): TurnActivityCounts {
  let toolCalls = 0;
  let toolResults = 0;
  let thinking = 0;
  for (const message of run) {
    if (message.kind === "tool-call") toolCalls += 1;
    else if (message.kind === "tool-result") toolResults += 1;
    else if (message.kind === "thinking") thinking += 1;
  }
  return { toolCalls, toolResults, thinking };
}

function lookupDuration(
  source: TurnActivityDurationSource | undefined,
  turnId: string
): number | null {
  if (source === undefined) return null;
  // Duck-typing 而非 instanceof Map：跨 realm / 自定义只读映射也应可用。
  const lookup = source as Partial<TurnActivityDurationLookup>;
  const value =
    typeof lookup.get === "function"
      ? lookup.get(turnId)
      : (source as Readonly<Record<string, number | null | undefined>>)[turnId];
  if (typeof value !== "number" || !Number.isFinite(value) || value < 0) return null;
  return value;
}

function messageRowKey(sessionId: string, message: TurnActivityMessage): string {
  const turnId = turnIdOf(message);
  return turnId === null
    ? `${sessionId}${TURN_ACTIVITY_KEY_SEP}fallback:${message.seq}`
    : `${sessionId}${TURN_ACTIVITY_KEY_SEP}turn:${turnId}${TURN_ACTIVITY_KEY_SEP}message:${message.seq}`;
}

/**
 * 把一段原序消息投影为「可见行 + 外层执行段 + 阻断终态行」。
 * 输出行序 = 输入消息序；任何不确定归属的执行条目都落到 message 行（逐工具折叠）。
 */
export function projectTurnActivity<M extends TurnActivityMessage>(
  sessionId: string,
  messages: readonly M[],
  options: TurnActivityProjectionOptions = {}
): TurnActivityProjection<M> {
  const turnInfo = deriveTurnInfo(messages);
  const rows: TurnActivityRow<M>[] = [];
  const segmentCountByTurn = new Map<string, number>();
  const emittedStatusTurns = new Set<string>();

  const emitStatusOnce = (turnId: string | null) => {
    if (turnId === null || emittedStatusTurns.has(turnId)) return;
    emittedStatusTurns.add(turnId);
    const status = turnInfo.get(turnId)?.status;
    if (status === "failed" || status === "interrupted" || status === "cancelled") {
      rows.push({
        type: "status",
        key: `${sessionId}${TURN_ACTIVITY_KEY_SEP}turn:${turnId}${TURN_ACTIVITY_KEY_SEP}status`,
        turnId,
        status,
      });
    }
  };

  let index = 0;
  while (index < messages.length) {
    const message = messages[index];
    if (!isProcessKind(message.kind)) {
      emitStatusOnce(turnIdOf(message));
      rows.push({
        type: "message",
        key: messageRowKey(sessionId, message),
        message,
        perToolFold: false,
      });
      index += 1;
      continue;
    }

    let end = index;
    while (end < messages.length && isProcessKind(messages[end].kind)) end += 1;
    const run = messages.slice(index, end);
    const runTurnId = consistentRunTurnId(run);
    const runTurnInfo = runTurnId === null ? undefined : turnInfo.get(runTurnId);
    const foldable = runTurnId !== null && runTurnInfo?.anchored === true;

    if (runTurnId !== null && foldable && runTurnInfo !== undefined) {
      const segmentIndex = (segmentCountByTurn.get(runTurnId) ?? 0) + 1;
      segmentCountByTurn.set(runTurnId, segmentIndex);
      emitStatusOnce(runTurnId);
      rows.push({
        type: "segment",
        key: turnActivitySegmentKey(sessionId, runTurnId, segmentIndex),
        sessionId,
        turnId: runTurnId,
        segmentIndex,
        messages: run,
        status: runTurnInfo.status,
        durationMs: lookupDuration(options.durationByTurn, runTurnId),
        isLastSegmentOfTurn: false,
        counts: countActivity(run),
      });
    } else {
      for (let cursor = index; cursor < end; cursor += 1) {
        const current = messages[cursor];
        emitStatusOnce(turnIdOf(current));
        rows.push({
          type: "message",
          key: messageRowKey(sessionId, current),
          message: current,
          perToolFold: true,
        });
      }
    }
    index = end;
  }

  // 回合级时长的展示位置：标出每个回合在可见窗口内的最后一个执行段。
  const lastSegmentKeyByTurn = new Map<string, string>();
  for (const row of rows) {
    if (row.type === "segment") lastSegmentKeyByTurn.set(row.turnId, row.key);
  }
  const finalizedRows: TurnActivityRow<M>[] = rows.map((row) =>
    row.type === "segment"
      ? { ...row, isLastSegmentOfTurn: lastSegmentKeyByTurn.get(row.turnId) === row.key }
      : row
  );

  return {
    sessionId,
    rows: finalizedRows,
    hasSegments: finalizedRows.some((row) => row.type === "segment"),
  };
}
