// 消息折叠共享纯函数：通用逐工具折叠与 Codex 回合外层投影共用此文件。
// 外层资格只消费来源已经下发的事实；不按颜色、时间、seq 或文本相似度猜回合。
import i18n from "@/i18n";
import type { ProjectedCommandExecution, ThreadProjection } from "./codexIpcApi";
import type { SessionMessage } from "./api";
import type { PublicNativeView } from "./opencodeNativeApi";

/** 原生正文行和详情页的一键入口共用同一折叠状态。 */
export interface NativeProcessFold {
  isCollapsed: (message: SessionMessage) => boolean;
  onToggle: (message: SessionMessage) => void;
}

/** 过程消息 kind：恒为可折叠对象（活会话运行中折叠语义的 wire 子集）
 *
 *  2026-11-22 任务 A：`system-note`（OpenCode synthetic 系统提醒，如切 agent 的
 *  Plan mode 提示）同样以默认折叠的过程消息呈现——它属会话可见历史，
 *  但不是用户消息，也不该占据助手的正式正文气泡。 */
export function isProcessKind(kind: string): boolean {
  return (
    kind === "thinking" || kind === "tool-call" || kind === "tool-result" || kind === "system-note"
  );
}

/** seq 是快照内的下标。用原生记录/调用 id 保留跨快照的折叠覆盖。 */
export function nativeProcessKeys(view: PublicNativeView | null): Map<number, string> {
  const keys = new Map<number, string>();
  if (!view) return keys;
  const occurrences = new Map<string, number>();
  for (const [index, message] of view.messages.entries()) {
    if (!isProcessKind(message.kind)) continue;
    const recordId = view.messageIds?.[message.seq];
    const previous = view.messages[index - 1];
    // 投影把工具结果紧跟在它的调用之后，但 toolCallIds 只记录调用行。
    const matchingCall =
      message.kind === "tool-result" &&
      previous?.kind === "tool-call" &&
      recordId === view.messageIds?.[previous.seq]
        ? view.toolCallIds?.[previous.seq]
        : undefined;
    const callId = view.toolCallIds?.[message.seq] ?? matchingCall;
    if (!recordId) {
      keys.set(message.seq, JSON.stringify([view.revision, message.seq]));
      continue;
    }
    const group = JSON.stringify([recordId, message.kind, callId]);
    const occurrence = occurrences.get(group) ?? 0;
    occurrences.set(group, occurrence + 1);
    keys.set(message.seq, `${group}:${occurrence}`);
  }
  return keys;
}

/**
 * 通用消息折叠资格（**逐工具判定的唯一来源**，UI-4/C09）。
 *
 * 只有明确的过程类别可以折叠：thinking / tool-call / tool-result，以及 Codex
 * canonical 执行项 `commandExecution`。用户输入、助手正文、结构化计划与一切
 * 未知类别**一律直显**——不得再用「是否最后一条 assistant」猜回合终稿，也不得
 * 因会话状态（idle/finished 总结模式、终端问答状态滞后）把实际答复藏起来。
 *
 * 消费方：ArchiveDetail 的逐条折叠、`projectTurnActivity` 的活动段判定；
 * SessionDetail 的通用折叠待 T12 释放后切到本函数。
 */
export function isProcessFoldable(message: { kind: string }): boolean {
  return isProcessKind(message.kind) || message.kind === "commandExecution";
}

/** 摘要只允许白名单短字段：描述最多取前 60 字符；绝不带整段命令/原始参数。 */
const SUMMARY_FIELD_MAX = 60;
/** 通用参数未提供可证明的脱敏标记，不能用于折叠摘要。 */
export function toolSummaryLabel(m: {
  kind: string;
  toolName?: string | null;
  toolArgs?: string | null;
}): string | null {
  // 保留兼容接口；原始工具参数可能包含秘密，字段名白名单不能证明安全。
  void m;
  return null;
}

/** 折叠行可消费的结构化事实（均为来源已下发的字段；缺失不回退解析正文）。 */
export interface CollapsedLabelMessage {
  kind: string;
  toolName?: string | null;
  toolArgs?: string | null;
  /** Codex canonical 执行项：服务端已脱敏/有界化；本层只取单行摘要。 */
  commandExecution?: {
    command?: string | null;
    redacted?: boolean;
    truncated?: boolean;
  } | null;
}

/** 原生执行项单行摘要（C14/UI-4）：只用服务端已授权、脱敏、有界的 command。
 *  压成单行并封顶摘要长度；redacted/truncated 如实附注；无 command 时返回
 *  null，由调用方回退动作名（不解析正文猜命令）。 */
function commandExecutionSummary(m: CollapsedLabelMessage): string | null {
  const execution = m.commandExecution;
  if (execution === null || execution === undefined) return null;
  const raw = typeof execution.command === "string" ? execution.command : "";
  const text = raw.replace(/\s+/g, " ").trim();
  if (text === "") return null;
  const marks: string[] = [];
  if (execution.redacted === true) marks.push(i18n.t("mobile.fold.redactedMark"));
  if (execution.truncated === true) marks.push(i18n.t("mobile.fold.truncatedMark"));
  const label = i18n.t("mobile.fold.commandSummary", {
    command: text.slice(0, SUMMARY_FIELD_MAX),
  });
  return marks.length > 0 ? `${label} · ${marks.join(" · ")}` : label;
}

/** 折叠行摘要标签（只读 kind/toolName/白名单摘要字段/结构化执行项，不读取正文猜类别）。 */
export function collapsedLabel(m: CollapsedLabelMessage): string {
  const summary = toolSummaryLabel(m);
  if (summary !== null) return summary;
  switch (m.kind) {
    case "thinking":
      return i18n.t("mobile.fold.thinking");
    case "commandExecution":
      return commandExecutionSummary(m) ?? i18n.t("mobile.fold.toolCallPlain");
    case "tool-call":
      return m.toolName
        ? i18n.t("mobile.fold.toolCall", { tool: m.toolName })
        : i18n.t("mobile.fold.toolCallPlain");
    case "tool-result":
      return i18n.t("mobile.fold.toolResult");
    case "system-note":
      return i18n.t("mobile.fold.systemNote");
    case "assistant":
    case "agentMessage":
      return i18n.t("mobile.fold.earlierReplies");
    case "plan":
      return i18n.t("mobile.fold.plan");
    default:
      return i18n.t("mobile.fold.collapsed");
  }
}

// ===== 通用消息稳定身份（分页不重名） =====

/**
 * 分页身份输入：只取跨页稳定的内容事实。`seq` **不参与**——`/session-messages`
 * 每次按修订后的 limit 重新编号（`content.rs` 的 `finalize`），同一消息在不同页
 * 的 `seq` 不同，不能当身份；翻页锚点与展开覆盖表必须用本文件的稳定键。
 */
export interface StableMessageIdentity {
  role: string;
  kind: string;
  ts: number | null;
  content: string;
  toolName?: string | null;
  toolArgs?: string | null;
}

const FNV_PRIME_1 = 0x01000193;
const FNV_PRIME_2 = 0x85ebca6b;
const FNV_OFFSET_1 = 0x811c9dc5;
const FNV_OFFSET_2 = 0x9e3779b9;
/** 字段分隔符：避免「ab」+「c」与「a」+「bc」拼成同一输入。 */
const FNV_FIELD_SEP = 0x1f;

/** 内容指纹：两条不同种子的 32 位 FNV-1a 串成 64 位十六进制。
 *  不把全文拼进键（长 tool-result 会放大内存与比较成本），也不重新解析正文；
 *  指纹只用于建索引，真实身份还叠加下面的稳定出现序号。 */
function messageFingerprint(m: StableMessageIdentity): string {
  let first = FNV_OFFSET_1;
  let second = FNV_OFFSET_2;
  const feed = (text: string) => {
    for (let index = 0; index < text.length; index += 1) {
      const code = text.charCodeAt(index);
      first = Math.imul(first ^ code, FNV_PRIME_1) >>> 0;
      second = Math.imul(second ^ code, FNV_PRIME_2) >>> 0;
    }
    first = Math.imul(first ^ FNV_FIELD_SEP, FNV_PRIME_1) >>> 0;
    second = Math.imul(second ^ FNV_FIELD_SEP, FNV_PRIME_2) >>> 0;
  };
  feed(m.role);
  feed(m.kind);
  feed(m.ts === null ? "" : String(m.ts));
  feed(m.toolName ?? "");
  feed(m.toolArgs ?? "");
  feed(m.content);
  return `${first.toString(16).padStart(8, "0")}${second.toString(16).padStart(8, "0")}`;
}

/**
 * 为整页消息生成稳定键（与入参下标一一对应）。
 *
 * 身份 = 内容指纹 + **从尾部数**的同指纹出现序号。尾部方向是分页稳定的关键：
 * 加大 limit 只会在文件尾窗前追加更早条目（`finalize` 取尾部），既有消息的
 * 相对尾距不变；同一内容出现多次（如两条相同 tool-result）也能各自稳定区分。
 * `seq` 重排、页窗口扩大都不会让相邻消息互借身份。
 */
export function stableMessageKeys(messages: readonly StableMessageIdentity[]): string[] {
  const keys = new Array<string>(messages.length);
  const seen = new Map<string, number>();
  for (let index = messages.length - 1; index >= 0; index -= 1) {
    const fingerprint = messageFingerprint(messages[index]);
    const occurrence = (seen.get(fingerprint) ?? 0) + 1;
    seen.set(fingerprint, occurrence);
    keys[index] = `${fingerprint}.${occurrence}`;
  }
  return keys;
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
  return isProcessFoldable(message);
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
