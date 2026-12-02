// 消息折叠共享纯函数：通用逐工具折叠与 Codex 回合外层投影共用此文件。
// 外层资格只消费来源已经下发的事实；不按颜色、时间、seq 或文本相似度猜回合。
import i18n from "@/i18n";
import type { ProjectedCommandExecution, ThreadProjection } from "./codexIpcApi";

/** 通用过程消息 kind：没有外层资格时仍沿用逐工具折叠。 */
export function isProcessKind(kind: string): boolean {
  return kind === "thinking" || kind === "tool-call" || kind === "tool-result";
}

/** 摘要只允许白名单短字段：描述最多取前 60 字符；绝不带整段命令/原始参数。 */
const SUMMARY_FIELD_MAX = 60;
/** 只有尺寸合适的合法 JSON 才参与摘要解析（与详情格式化同一上限纪律）。 */
const SUMMARY_ARGS_MAX = 20_000;

function parseSummaryArgs(toolArgs: string | null | undefined): unknown {
  if (typeof toolArgs !== "string" || toolArgs.length === 0 || toolArgs.length > SUMMARY_ARGS_MAX) {
    return null;
  }
  try {
    return JSON.parse(toolArgs);
  } catch {
    return null; // 非法 JSON 不猜字段
  }
}

function summaryField(args: unknown, keys: readonly string[]): string | null {
  if (args === null || typeof args !== "object" || Array.isArray(args)) return null;
  for (const key of keys) {
    const value = (args as Record<string, unknown>)[key];
    if (typeof value === "string") {
      const text = value.replace(/\s+/g, " ").trim();
      if (text !== "") return text.slice(0, SUMMARY_FIELD_MAX);
    }
  }
  return null;
}

/** 单行工具摘要（C14）：`Skill` → 技能名；`Agent` → 子 Agent + 描述；未知工具只在
 *  有白名单描述字段时附一句，否则返回 null 由调用方回落动作名。 */
export function toolSummaryLabel(m: {
  kind: string;
  toolName?: string | null;
  toolArgs?: string | null;
}): string | null {
  if (m.kind !== "tool-call" && m.kind !== "commandExecution") return null;
  const name = typeof m.toolName === "string" ? m.toolName.trim() : "";
  const lower = name.toLowerCase();
  const args = parseSummaryArgs(m.toolArgs);
  if (lower === "skill" || lower === "skills") {
    const skill = summaryField(args, ["skill", "skill_name", "name"]);
    if (skill !== null) return i18n.t("mobile.fold.skillSummary", { name: skill });
    return null;
  }
  if (lower === "agent" || lower === "task" || lower === "subagent") {
    const agent = summaryField(args, ["subagent_type", "agent_type", "agent", "name"]);
    const description = summaryField(args, ["description", "summary"]);
    if (agent !== null && description !== null) {
      return i18n.t("mobile.fold.agentSummaryWithDescription", { agent, description });
    }
    if (agent !== null) return i18n.t("mobile.fold.agentSummary", { agent });
    if (description !== null) return i18n.t("mobile.fold.agentSummaryPlain", { description });
    return null;
  }
  const description = summaryField(args, ["description"]);
  if (name !== "" && description !== null) {
    return i18n.t("mobile.fold.toolCallWithDescription", { tool: name, description });
  }
  return null;
}

/** 折叠行摘要标签（只读 kind/toolName/白名单摘要字段，不读取正文猜类别）。 */
export function collapsedLabel(m: {
  kind: string;
  toolName?: string | null;
  toolArgs?: string | null;
}): string {
  const summary = toolSummaryLabel(m);
  if (summary !== null) return summary;
  switch (m.kind) {
    case "thinking":
      return i18n.t("mobile.fold.thinking");
    case "tool-call":
    case "commandExecution":
      return m.toolName
        ? i18n.t("mobile.fold.toolCall", { tool: m.toolName })
        : i18n.t("mobile.fold.toolCallPlain");
    case "tool-result":
      return i18n.t("mobile.fold.toolResult");
    case "assistant":
    case "agentMessage":
      return i18n.t("mobile.fold.earlierReplies");
    case "plan":
      return i18n.t("mobile.fold.plan");
    default:
      return i18n.t("mobile.fold.collapsed");
  }
}

// ===== 外层工作段投影 =====

/** Codex ProjectedMessage 可直接传入（seq 不是它的身份）；通用来源仍用 seq。 */
export interface TurnActivityMessage {
  seq?: number;
  /** 来源稳定消息身份。Codex 外层折叠与 pending 关联都要求它存在。 */
  id?: string;
  role: string;
  kind: string;
  ts: number | null;
  toolName?: string | null;
  /** 通用来源的原始参数串（只用于白名单单行摘要；缺失不猜）。 */
  toolArgs?: string | null;
  turnId?: string | null;
  turnStatus?: string | null;
  collapsed?: boolean;
  /** UI-A 结构化执行项；旧载荷缺失时不能进入 Codex 外层。 */
  commandExecution?: ProjectedCommandExecution;
}

/**
 * 外层分组资格。生产只允许 `codexDesktop`；`synthetic` 仅供组件/纯函数样例，
 * 不是任何真实宿主能力声明。调用方不能用 synthetic 绕过生产来源门槛。
 */
export type TurnActivitySource =
  | {
      kind: "codexDesktop";
      contentState: ThreadProjection["contentState"];
      stale: boolean;
      /** 当前尾窗的消息/item 身份；缓存页与 retained 不在其中。 */
      freshMessageIds: ReadonlySet<string>;
      freshTurnIds: ReadonlySet<string>;
    }
  | { kind: "synthetic"; contentState: "ready"; stale: false };

/** useCodexThread 与 SessionDetail 共用的来源资格构造；不补猜缺失状态。 */
export function codexTurnActivitySource(
  projection: Pick<ThreadProjection, "contentState" | "stale" | "messages">
): TurnActivitySource {
  return {
    kind: "codexDesktop",
    contentState: projection.contentState,
    stale: projection.stale,
    freshMessageIds: new Set(projection.messages.map((message) => message.id)),
    freshTurnIds: new Set(
      projection.messages
        .map((message) => nonEmptyString(message.turnId))
        .filter((turnId): turnId is string => turnId !== null)
    ),
  };
}

export type TurnActivityStatus =
  "inProgress" | "completed" | "failed" | "interrupted" | "cancelled";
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

export interface TurnActivityCounts {
  toolCalls: number;
  toolResults: number;
  thinking: number;
}

export interface TurnActivityMessageRow<M extends TurnActivityMessage> {
  type: "message";
  key: string;
  message: M;
  perToolFold: boolean;
}

export interface TurnActivitySegmentRow<M extends TurnActivityMessage> {
  type: "segment";
  key: string;
  sessionId: string;
  turnId: string;
  segmentIndex: number;
  messages: readonly M[];
  status: TurnActivityStatus | null;
  durationMs: number | null;
  isLastSegmentOfTurn: boolean;
  counts: TurnActivityCounts;
}

export interface TurnActivityStatusRow {
  type: "status";
  key: string;
  turnId: string;
  status: TurnActivityBlockedStatus;
}

/** PendingView 的最小结构兼容面；字段缺失 = 无归属，不从 requestKey 解析。 */
export interface TurnActivityPending {
  requestKey: string;
  turnId?: string | null;
  itemId?: string | null;
  turnStatus?: string | null;
}

export interface TurnActivityPendingRow<P extends TurnActivityPending> {
  type: "pending";
  key: string;
  turnId: string | null;
  pending: P;
}

export type TurnActivityRow<
  M extends TurnActivityMessage,
  P extends TurnActivityPending = TurnActivityPending,
> =
  | TurnActivityMessageRow<M>
  | TurnActivitySegmentRow<M>
  | TurnActivityStatusRow
  | TurnActivityPendingRow<P>;

export interface TurnActivityDurationLookup {
  get(turnId: string): number | null | undefined;
}
export type TurnActivityDurationSource =
  TurnActivityDurationLookup | Readonly<Record<string, number | null | undefined>>;

export interface TurnActivityProjectionOptions<
  P extends TurnActivityPending = TurnActivityPending,
> {
  /** 未传 = 不具备外层资格；所有执行项逐工具呈现。 */
  source?: TurnActivitySource;
  /** 当前真实 pending；操作卡插在对应 item 后，未知归属时追加在末尾且关闭外层。 */
  pending?: readonly P[];
  durationByTurn?: TurnActivityDurationSource;
}

export interface TurnActivityProjection<
  M extends TurnActivityMessage,
  P extends TurnActivityPending = TurnActivityPending,
> {
  sessionId: string;
  rows: readonly TurnActivityRow<M, P>[];
  hasSegments: boolean;
}

const KEY_SEP = "";

export function turnActivitySegmentKey(
  sessionId: string,
  turnId: string,
  segmentIndex: number,
  anchorItemId?: string
): string {
  const segment = anchorItemId ? `item:${anchorItemId}` : `segment:${segmentIndex}`;
  return `${sessionId}${KEY_SEP}turn:${turnId}${KEY_SEP}${segment}`;
}

export function turnActivityEntryKey(segmentKey: string, entryIndex: number): string {
  return `${segmentKey}${KEY_SEP}entry:${entryIndex}`;
}

/** Codex 内层工具身份不随 pending 改分段而变化。 */
export function turnActivityItemEntryKey(
  sessionId: string,
  turnId: string,
  itemId: string
): string {
  return `${sessionId}${KEY_SEP}turn:${turnId}${KEY_SEP}entry-item:${itemId}`;
}

function nonEmptyString(value: unknown): string | null {
  if (typeof value !== "string") return null;
  const trimmed = value.trim();
  return trimmed === "" ? null : trimmed;
}

function turnIdOf(message: Pick<TurnActivityMessage, "turnId">): string | null {
  return nonEmptyString(message.turnId);
}

function messageIdOf(message: TurnActivityMessage): string | null {
  return nonEmptyString(message.id);
}

function turnStatusOf(
  message: Pick<TurnActivityMessage, "turnStatus">
): TurnActivityStatus | "unknown" | null {
  const raw = nonEmptyString(message.turnStatus);
  if (raw === null) return null;
  return TURN_ACTIVITY_STATUS_SET.has(raw) ? (raw as TurnActivityStatus) : "unknown";
}

function isUserKind(kind: string): boolean {
  return kind === "user" || kind === "userMessage";
}

function isFinalBodyKind(kind: string): boolean {
  return kind === "assistant" || kind === "agentMessage";
}

function isActivityMessage(message: TurnActivityMessage): boolean {
  return isProcessKind(message.kind) || message.kind === "commandExecution";
}

/** Desktop canonical 已投影类别白名单。新/未知 item 一律可见，但关闭该 Turn 外层。 */
const CODEX_VISIBLE_KINDS: ReadonlySet<string> = new Set([
  "userMessage",
  "steeringUserMessage",
  "agentMessage",
  "error",
  "commandExecution",
  "imageGeneration",
  "fileChange",
  "imageView",
]);

function validCommandExecution(message: TurnActivityMessage): boolean {
  const value = message.commandExecution;
  return (
    value !== undefined &&
    typeof value === "object" &&
    value !== null &&
    nonEmptyString(value.status) !== null
  );
}

interface TurnInfo {
  firstIndex: number;
  anchored: boolean;
  status: TurnActivityStatus | null;
  eligible: boolean;
}

function sourceQualified(source: TurnActivitySource | undefined): boolean {
  if (source === undefined) return false;
  if (source.kind === "synthetic") return true;
  return source.stale === false && source.contentState === "ready";
}

function deriveTurnInfo<M extends TurnActivityMessage, P extends TurnActivityPending>(
  messages: readonly M[],
  source: TurnActivitySource | undefined,
  pending: readonly P[]
): Map<string, TurnInfo> {
  const indicesByTurn = new Map<string, number[]>();
  const turnOrder: string[] = [];
  messages.forEach((message, index) => {
    const turnId = turnIdOf(message);
    if (turnId === null) return;
    const existing = indicesByTurn.get(turnId);
    if (existing) existing.push(index);
    else {
      indicesByTurn.set(turnId, [index]);
      turnOrder.push(turnId);
    }
  });

  const info = new Map<string, TurnInfo>();
  const qualified = sourceQualified(source);
  const hasUnattributedMessage =
    source?.kind === "codexDesktop" && messages.some((message) => turnIdOf(message) === null);
  for (const turnId of turnOrder) {
    const indices = indicesByTurn.get(turnId) ?? [];
    const firstIndex = indices[0] ?? 0;
    const newestIndex =
      source?.kind === "codexDesktop"
        ? indices
            .slice()
            .reverse()
            .find((index) => source.freshMessageIds.has(messageIdOf(messages[index]) ?? ""))
        : (indices[indices.length - 1] ?? 0);
    const fresh =
      source?.kind !== "codexDesktop" ||
      (newestIndex !== undefined && source.freshTurnIds.has(turnId));
    const newestStatus = newestIndex === undefined ? null : turnStatusOf(messages[newestIndex]);
    const status =
      !fresh || newestStatus === null || newestStatus === "unknown" ? null : newestStatus;
    let eligible =
      qualified && fresh && !hasUnattributedMessage && isUserKind(messages[firstIndex]?.kind ?? "");
    if (source?.kind === "codexDesktop") {
      // 只有当前尾窗同 Turn 的最新消息可决定状态；缓存独有 Turn 永远不成组。
      eligible = eligible && status !== null;
      if (status === "completed") {
        eligible = eligible && indices.some((index) => isFinalBodyKind(messages[index].kind));
      }
      for (const index of indices) {
        const message = messages[index];
        if (messageIdOf(message) === null || !CODEX_VISIBLE_KINDS.has(message.kind)) {
          eligible = false;
        }
        if (message.kind === "commandExecution" && !validCommandExecution(message)) {
          eligible = false;
        }
      }
    }
    info.set(turnId, {
      firstIndex,
      anchored: isUserKind(messages[firstIndex]?.kind ?? ""),
      status,
      eligible,
    });
  }

  if (source?.kind === "codexDesktop" && pending.length > 0) {
    const itemTurns = new Map<string, Set<string>>();
    for (const message of messages) {
      const itemId = messageIdOf(message);
      const turnId = turnIdOf(message);
      if (itemId === null || turnId === null) continue;
      const turns = itemTurns.get(itemId) ?? new Set<string>();
      turns.add(turnId);
      itemTurns.set(itemId, turns);
    }
    const disableAll = () => {
      for (const turn of info.values()) turn.eligible = false;
    };
    for (const card of pending) {
      const turnId = nonEmptyString(card.turnId);
      const itemId = nonEmptyString(card.itemId);
      if (turnId === null) {
        disableAll();
        continue;
      }
      const turn = info.get(turnId);
      if (itemId === null) {
        if (turn) turn.eligible = false;
        continue;
      }
      const candidateTurns = itemTurns.get(itemId);
      const matchingItems = messages.filter(
        (message) => messageIdOf(message) === itemId && turnIdOf(message) === turnId
      );
      if (
        candidateTurns === undefined ||
        candidateTurns.size !== 1 ||
        !candidateTurns.has(turnId) ||
        matchingItems.length !== 1
      ) {
        // 请求参数互相矛盾/重复：不替它选择 Turn，也不让邻近 Turn 承担其上下文。
        if (turn) turn.eligible = false;
        if (candidateTurns !== undefined) disableAll();
        continue;
      }
      if (
        turn &&
        matchingItems[0].kind !== "commandExecution" &&
        matchingItems[0].kind !== "fileChange"
      ) {
        turn.eligible = false;
      }
    }
  }
  return info;
}

function consistentRunTurnId<M extends TurnActivityMessage>(run: readonly M[]): string | null {
  const first = run.length > 0 ? turnIdOf(run[0]) : null;
  if (first === null) return null;
  return run.every((message) => turnIdOf(message) === first) ? first : null;
}

function countActivity<M extends TurnActivityMessage>(run: readonly M[]): TurnActivityCounts {
  let toolCalls = 0;
  let toolResults = 0;
  let thinking = 0;
  for (const message of run) {
    if (message.kind === "tool-call" || message.kind === "commandExecution") toolCalls += 1;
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
  const messageId = messageIdOf(message);
  const identity = messageId ?? `seq:${message.seq ?? "unknown"}`;
  return turnId === null
    ? `${sessionId}${KEY_SEP}fallback:${identity}`
    : `${sessionId}${KEY_SEP}turn:${turnId}${KEY_SEP}message:${identity}`;
}

/**
 * 原序消息 + 当前 pending → 可见正文/操作卡 + 可折叠执行段 + 非成功状态行。
 * 只有显式合格来源、完整 Turn 起点、稳定 item 身份、明确最新状态与全部关键内容
 * 归属同时成立才生成 segment；否则只把执行项标为 perToolFold，正文顺序不变。
 */
export function projectTurnActivity<
  M extends TurnActivityMessage,
  P extends TurnActivityPending = TurnActivityPending,
>(
  sessionId: string,
  messages: readonly M[],
  options: TurnActivityProjectionOptions<P> = {}
): TurnActivityProjection<M, P> {
  const pending = options.pending ?? [];
  const turnInfo = deriveTurnInfo(messages, options.source, pending);
  const rows: TurnActivityRow<M, P>[] = [];
  const segmentCountByTurn = new Map<string, number>();
  const emittedStatusTurns = new Set<string>();
  const pendingAfter = new Map<string, P[]>();
  const unanchoredPending: P[] = [];
  for (const card of pending) {
    const turnId = nonEmptyString(card.turnId);
    const itemId = nonEmptyString(card.itemId);
    const exactMatches = messages.filter(
      (message) => turnIdOf(message) === turnId && messageIdOf(message) === itemId
    );
    const allItemMatches = messages.filter((message) => messageIdOf(message) === itemId);
    if (
      turnId !== null &&
      itemId !== null &&
      exactMatches.length === 1 &&
      allItemMatches.length === 1
    ) {
      const attached = pendingAfter.get(itemId) ?? [];
      attached.push(card);
      pendingAfter.set(itemId, attached);
    } else {
      unanchoredPending.push(card);
    }
  }

  const emitStatusOnce = (turnId: string | null, explicitStatus?: TurnActivityStatus | null) => {
    if (turnId === null || emittedStatusTurns.has(turnId)) return;
    const status = explicitStatus === undefined ? turnInfo.get(turnId)?.status : explicitStatus;
    if (status === "failed" || status === "interrupted" || status === "cancelled") {
      emittedStatusTurns.add(turnId);
      rows.push({
        type: "status",
        key: `${sessionId}${KEY_SEP}turn:${turnId}${KEY_SEP}status`,
        turnId,
        status,
      });
    }
  };

  const pendingKeyCounts = new Map<string, number>();
  const emitPending = (card: P) => {
    const turnId = nonEmptyString(card.turnId);
    const rawStatus = turnStatusOf(card);
    const turn = turnId === null ? undefined : turnInfo.get(turnId);
    const freshStatus = turn?.status ?? (rawStatus === "unknown" ? null : rawStatus);
    emitStatusOnce(turnId, freshStatus);
    const identity = `${nonEmptyString(card.requestKey) ?? "<missing>"}:${turnId ?? "unknown"}:${nonEmptyString(card.itemId) ?? "unknown"}`;
    const occurrence = (pendingKeyCounts.get(identity) ?? 0) + 1;
    pendingKeyCounts.set(identity, occurrence);
    rows.push({
      type: "pending",
      key: `${sessionId}${KEY_SEP}pending:${identity}${occurrence > 1 ? `#${occurrence}` : ""}`,
      turnId,
      pending: card,
    });
  };
  const emitPendingAfter = (message: M) => {
    const id = messageIdOf(message);
    for (const card of (id === null ? undefined : pendingAfter.get(id)) ?? []) emitPending(card);
  };

  let index = 0;
  while (index < messages.length) {
    const message = messages[index];
    if (!isActivityMessage(message)) {
      emitStatusOnce(turnIdOf(message));
      rows.push({
        type: "message",
        key: messageRowKey(sessionId, message),
        message,
        perToolFold: false,
      });
      emitPendingAfter(message);
      index += 1;
      continue;
    }

    // pending 是执行段的真实边界：即使相邻两条都是工具，也必须先出操作卡。
    let end = index + 1;
    while (
      end < messages.length &&
      isActivityMessage(messages[end]) &&
      !pendingAfter.has(messageIdOf(messages[end - 1]) ?? "")
    ) {
      end += 1;
    }
    const run = messages.slice(index, end);
    const runTurnId = consistentRunTurnId(run);
    const runTurnInfo = runTurnId === null ? undefined : turnInfo.get(runTurnId);
    const foldable = runTurnId !== null && runTurnInfo?.eligible === true;

    if (runTurnId !== null && foldable && runTurnInfo !== undefined) {
      const segmentIndex = (segmentCountByTurn.get(runTurnId) ?? 0) + 1;
      segmentCountByTurn.set(runTurnId, segmentIndex);
      emitStatusOnce(runTurnId);
      rows.push({
        type: "segment",
        key: turnActivitySegmentKey(
          sessionId,
          runTurnId,
          segmentIndex,
          options.source?.kind === "codexDesktop" ? (messageIdOf(run[0]) ?? undefined) : undefined
        ),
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
      for (const current of run) {
        emitStatusOnce(turnIdOf(current));
        rows.push({
          type: "message",
          key: messageRowKey(sessionId, current),
          message: current,
          perToolFold: true,
        });
      }
    }
    for (const current of run) emitPendingAfter(current);
    index = end;
  }
  for (const card of unanchoredPending) emitPending(card);

  const lastSegmentKeyByTurn = new Map<string, string>();
  for (const row of rows) {
    if (row.type === "segment") lastSegmentKeyByTurn.set(row.turnId, row.key);
  }
  const finalizedRows: TurnActivityRow<M, P>[] = rows.map((row) =>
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
