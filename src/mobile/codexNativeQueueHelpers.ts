import { hash } from "fast-sha256";
import i18n from "@/i18n";
import type { SendInfo } from "./api";

/** 原生队列阶段（手机侧展示档；与服务端 `phase` 的映射见 `nativeQueueVariant`）。
 *  `pending` = `about_to_spawn`（写前冻结事务已提交、CLI 尚在途）：既不是「已入队」，
 *  也不是未知终态——只表示「已提交、等待确认」。 */
export type NativeQueueVariant =
  | "pending"
  | "queued"
  | "observed"
  | "replied"
  | "not_sent"
  | "unknown";

/** 非终态阶段的单调序：`pending` < `queued` < `observed`。 */
export const NATIVE_QUEUE_RANK: Record<NativeQueueVariant, number> = {
  pending: 0,
  queued: 1,
  observed: 2,
  replied: 3,
  not_sent: 3,
  unknown: 4,
};

/** 终态判定：`unknown` 只有服务端结论才是终态；本地未确认 unknown 可收敛。 */
export function isNativeQueueTerminalVariant(
  variant: NativeQueueVariant,
  provisional = false
): boolean {
  return variant === "replied" || variant === "not_sent" || (variant === "unknown" && !provisional);
}

/** 有界只读轮询：步长 2s、上限 180s（§6.2）。 */
export const NATIVE_QUEUE_POLL_MS = 2000;
export const NATIVE_QUEUE_POLL_MAX_MS = 180_000;
/** 手动只读核对的单次时限（独立于 180s 自动轮询预算）。 */
export const NATIVE_QUEUE_MANUAL_TIMEOUT_MS = 10_000;

export interface NativeQueueAnchor {
  actionId: string;
  actionTicket: string;
  threadId: string;
  scopeKey: string;
  draftVersion: number;
  textVersion: number;
  textDigest?: string;
  hostGenerationDigest?: string;
  ownerToken: string;
  createdAt?: number;
  deadlineAt?: number;
  admission?: "queued" | "observed";
}

const NQ_SCOPE_ANCHOR_PREFIX = "tuvis:nq:v2:";
const NQ_ACTION_ANCHOR_PREFIX = "tuvis:nq-anchor:v1:";
const NQ_SETTLED_PREFIX = "tuvis:nq-settled:v1:";

export function digestNqText(text: string): string {
  return Array.from(hash(new TextEncoder().encode(text)), (b) =>
    b.toString(16).padStart(2, "0")
  ).join("");
}

export function nativeQueueActionAnchorKey(scopeKey: string, actionId: string): string {
  return `${NQ_ACTION_ANCHOR_PREFIX}${JSON.stringify([scopeKey, actionId])}`;
}

function nativeQueueSettledKey(scopeKey: string, actionId: string): string {
  return `${NQ_SETTLED_PREFIX}${JSON.stringify([scopeKey, actionId])}`;
}

export function nativeQueueScopeParts(scopeKey: string | null): [string, string, string] | null {
  if (!scopeKey || !scopeKey.startsWith(NQ_SCOPE_ANCHOR_PREFIX)) return null;
  try {
    const parts = JSON.parse(scopeKey.slice(NQ_SCOPE_ANCHOR_PREFIX.length)) as unknown;
    if (!Array.isArray(parts) || parts.length < 3) return null;
    const [pairingScope, hostId, threadId] = parts;
    return typeof pairingScope === "string" &&
      typeof hostId === "string" &&
      typeof threadId === "string"
      ? [pairingScope, hostId, threadId]
      : null;
  } catch {
    return null;
  }
}

interface NativeQueueSettledTicket {
  actionId: string;
  actionTicket: string;
}

function parseNativeQueueSettledEntry(raw: string | null): NativeQueueSettledTicket[] {
  try {
    const parsed = raw ? (JSON.parse(raw) as unknown) : null;
    if (Array.isArray(parsed)) {
      return parsed.filter(
        (entry): entry is NativeQueueSettledTicket =>
          !!entry &&
          typeof entry === "object" &&
          typeof (entry as { actionId?: unknown }).actionId === "string" &&
          typeof (entry as { actionTicket?: unknown }).actionTicket === "string"
      );
    }
    return parsed &&
      typeof parsed === "object" &&
      typeof (parsed as { actionId?: unknown }).actionId === "string" &&
      typeof (parsed as { actionTicket?: unknown }).actionTicket === "string"
      ? [parsed as NativeQueueSettledTicket]
      : [];
  } catch {
    return [];
  }
}

export function readNativeQueueSettledTickets(
  scopeKey: string | null
): NativeQueueSettledTicket[] {
  if (!scopeKey) return [];
  const tickets: NativeQueueSettledTicket[] = [];
  const seen = new Set<string>();
  const push = (entries: NativeQueueSettledTicket[]) => {
    for (const entry of entries) {
      const id = JSON.stringify([entry.actionId, entry.actionTicket]);
      if (seen.has(id)) continue;
      seen.add(id);
      tickets.push(entry);
    }
  };
  try {
    for (let index = 0; index < localStorage.length; index += 1) {
      const key = localStorage.key(index);
      if (!key || !key.startsWith(NQ_SETTLED_PREFIX)) continue;
      const raw = localStorage.getItem(key);
      if (key === `${NQ_SETTLED_PREFIX}${scopeKey}`) {
        push(parseNativeQueueSettledEntry(raw));
        continue;
      }
      try {
        const parts = JSON.parse(key.slice(NQ_SETTLED_PREFIX.length)) as unknown;
        if (!Array.isArray(parts) || parts[0] !== scopeKey) continue;
      } catch {
        continue;
      }
      push(parseNativeQueueSettledEntry(raw));
    }
  } catch {
    return tickets;
  }
  return tickets;
}

export function persistNativeQueueSettledTicket(
  scopeKey: string,
  actionId: string,
  actionTicket: string
): boolean {
  try {
    const entries = readNativeQueueSettledTickets(scopeKey);
    if (
      entries.some(
        (entry) =>
          entry.actionId === actionId ||
          (actionTicket !== "" && entry.actionTicket === actionTicket)
      )
    )
      return true;
    localStorage.setItem(
      nativeQueueSettledKey(scopeKey, actionId),
      JSON.stringify({ actionId, actionTicket })
    );
  } catch {
    return false;
  }
  try {
    const keys: string[] = [];
    for (let index = 0; index < localStorage.length; index += 1) {
      const key = localStorage.key(index);
      if (!key || !key.startsWith(NQ_SETTLED_PREFIX)) continue;
      try {
        const parts = JSON.parse(key.slice(NQ_SETTLED_PREFIX.length)) as unknown;
        if (Array.isArray(parts) && parts[0] === scopeKey) keys.push(key);
      } catch {
        /* 损坏键：不修剪。 */
      }
    }
    if (keys.length > 200) {
      for (const key of keys.slice(0, keys.length - 200)) localStorage.removeItem(key);
    }
  } catch {
    /* 修剪失败不影响已落盘事实。 */
  }
  return true;
}

export function nativeQueueTicketSettled(
  scopeKey: string | null,
  ticket: { actionId: string; actionTicket: string }
): boolean {
  return readNativeQueueSettledTickets(scopeKey).some(
    (entry) =>
      entry.actionId === ticket.actionId ||
      (!!ticket.actionTicket && entry.actionTicket === ticket.actionTicket)
  );
}

export function nativeQueueRecoveryKey(
  session: { id: string; agentType?: string; form?: string },
  info: SendInfo | null
): string | null {
  if (session.agentType !== "codex" || session.form !== "app") return null;
  if (!info?.pairingScope || !info.hostId) return null;
  return `${NQ_SCOPE_ANCHOR_PREFIX}${JSON.stringify([info.pairingScope, info.hostId, session.id])}`;
}

let nativeQueueOwnerSequence = 0;
export function newNativeQueueOwnerToken(): string {
  nativeQueueOwnerSequence += 1;
  return `nqo-${Date.now().toString(36)}-${nativeQueueOwnerSequence}-${Math.random()
    .toString(36)
    .slice(2, 10)}`;
}

function parseNativeQueueAnchor(raw: string | null | undefined): NativeQueueAnchor | null {
  try {
    const entry = raw && (JSON.parse(raw) as Partial<NativeQueueAnchor> | null);
    return entry &&
      typeof entry.actionId === "string" &&
      entry.actionId &&
      typeof entry.actionTicket === "string" &&
      entry.actionTicket &&
      typeof entry.threadId === "string" &&
      typeof entry.draftVersion === "number" &&
      typeof entry.textVersion === "number" &&
      typeof entry.scopeKey === "string"
      ? ({
          ...entry,
          ownerToken: typeof entry.ownerToken === "string" ? entry.ownerToken : "",
          admission:
            entry.admission === "observed"
              ? "observed"
              : entry.admission === "queued"
                ? "queued"
                : undefined,
        } as NativeQueueAnchor)
      : null;
  } catch {
    return null;
  }
}

export function readNativeQueueAnchor(key: string): NativeQueueAnchor | null {
  try {
    return parseNativeQueueAnchor(localStorage.getItem(key));
  } catch {
    return null;
  }
}

export function readNativeQueueAnchorByAction(
  scopeKey: string,
  actionId: string
): NativeQueueAnchor | null {
  try {
    return parseNativeQueueAnchor(
      localStorage.getItem(nativeQueueActionAnchorKey(scopeKey, actionId))
    );
  } catch {
    return null;
  }
}

export function readNativeQueueScopeAnchors(scopeKey: string): NativeQueueAnchor[] {
  const seen = new Set<string>();
  const anchors: NativeQueueAnchor[] = [];
  const push = (anchor: NativeQueueAnchor | null) => {
    if (!anchor || seen.has(anchor.actionId)) return;
    seen.add(anchor.actionId);
    anchors.push(anchor);
  };
  push(readNativeQueueAnchor(scopeKey));
  try {
    for (let index = 0; index < localStorage.length; index += 1) {
      const key = localStorage.key(index);
      if (!key || !key.startsWith(NQ_ACTION_ANCHOR_PREFIX)) continue;
      const entry = parseNativeQueueAnchor(localStorage.getItem(key));
      if (entry?.scopeKey === scopeKey) push(entry);
    }
  } catch {
    /* 存储不可用。 */
  }
  return anchors;
}

export function removeNativeQueueAnchor(scopeKey: string, actionId: string): void {
  try {
    if (readNativeQueueAnchor(scopeKey)?.actionId === actionId) localStorage.removeItem(scopeKey);
  } catch {
    /* 存储不可用。 */
  }
  try {
    localStorage.removeItem(nativeQueueActionAnchorKey(scopeKey, actionId));
  } catch {
    /* 同上。 */
  }
}

export function nativeQueueAnchorRecency(anchor: NativeQueueAnchor): number {
  if (anchor.deadlineAt !== undefined) return anchor.deadlineAt;
  if (anchor.createdAt !== undefined) return anchor.createdAt;
  return 0;
}

export function findNativeQueueThreadScopeKey(
  threadId: string,
  pairing: { pairingScope: string; hostId: string }
): string | null {
  let chosen: NativeQueueAnchor | null = null;
  try {
    for (let index = 0; index < localStorage.length; index += 1) {
      const key = localStorage.key(index);
      if (!key) continue;
      if (!key.startsWith(NQ_ACTION_ANCHOR_PREFIX) && !key.startsWith(NQ_SCOPE_ANCHOR_PREFIX))
        continue;
      const anchor = parseNativeQueueAnchor(localStorage.getItem(key));
      if (!anchor || anchor.threadId !== threadId) continue;
      const parts = nativeQueueScopeParts(anchor.scopeKey);
      if (
        !parts ||
        parts[0] !== pairing.pairingScope ||
        parts[1] !== pairing.hostId ||
        parts[2] !== threadId
      )
        continue;
      if (chosen === null || nativeQueueAnchorRecency(anchor) > nativeQueueAnchorRecency(chosen))
        chosen = anchor;
    }
  } catch {
    /* 存储读异常。 */
  }
  return chosen === null ? null : chosen.scopeKey;
}

export function recordNativeQueueAdmission(
  scopeKey: string,
  actionId: string,
  admission: "queued" | "observed"
): void {
  try {
    for (const key of [scopeKey, nativeQueueActionAnchorKey(scopeKey, actionId)]) {
      const anchor = readNativeQueueAnchor(key);
      if (!anchor || anchor.actionId !== actionId || anchor.scopeKey !== scopeKey) continue;
      if (!anchor.actionTicket) continue;
      if (anchor.admission === "observed") continue;
      if (anchor.admission === "queued" && admission === "queued") continue;
      localStorage.setItem(key, JSON.stringify({ ...anchor, admission }));
    }
  } catch {
    /* 证据写入失败。 */
  }
}

export function nativeQueueVariant(view: {
  status?: string;
  phase?: string;
}): NativeQueueVariant | null {
  if (view.phase === "about_to_spawn") return "pending";
  switch (view.status) {
    case "desktop_native_queue_queued":
      return "queued";
    case "desktop_native_queue_observed":
      return "observed";
    case "desktop_native_queue_replied":
      return "replied";
    case "desktop_native_queue_not_sent":
      return "not_sent";
    case "desktop_native_queue_unknown":
      return "unknown";
  }
  switch (view.phase) {
    case "queued_waiting":
      return "queued";
    case "observed_in_thread":
      return "observed";
    case "replied_completed":
      return "replied";
    case "not_sent":
      return "not_sent";
    case "unknown":
      return "unknown";
    default:
      return null;
  }
}

export function nativeQueueReasonCopy(reasonCode: string | null | undefined): string | null {
  switch (reasonCode) {
    case "nq_cli_timeout":
      return i18n.t("mobile.codex.composer.desktopNativeQueue_reason_cliTimeout");
    case "nq_cli_exit_nonzero":
      return i18n.t("mobile.codex.composer.desktopNativeQueue_reason_cliExit");
    case "nq_cli_no_queue_id":
      return i18n.t("mobile.codex.composer.desktopNativeQueue_reason_noQueueId");
    case "nq_ledger_commit_failed":
      return i18n.t("mobile.codex.composer.desktopNativeQueue_reason_ledger");
    case "nq_interrupted_in_flight":
      return i18n.t("mobile.codex.composer.desktopNativeQueue_reason_interrupted");
    case "nq_ticket_expired":
      return i18n.t("mobile.codex.composer.desktopNativeQueue_reason_ticketExpired");
    case "nq_ambiguous_user_messages":
      return i18n.t("mobile.codex.composer.desktopNativeQueue_reason_ambiguousUser");
    case "nq_turn_relation_unclear":
      return i18n.t("mobile.codex.composer.desktopNativeQueue_reason_turnRelation");
    case "nq_rollout_generation_changed":
    case "nq_host_generation_changed":
      return i18n.t("mobile.codex.composer.desktopNativeQueue_reason_generationChanged");
    case "nq_rollout_malformed":
    case "nq_rollout_prefix_mismatch":
      return i18n.t("mobile.codex.composer.desktopNativeQueue_reason_historyUnreadable");
    case "nq_cli_object_changed":
      return i18n.t("mobile.codex.composer.desktopNativeQueue_reason_cliObjectChanged");
    case "nq_freeze_task_failed":
      return i18n.t("mobile.codex.composer.desktopNativeQueue_reason_freezeTaskFailed");
    case "nq_action_unresolved":
      return i18n.t("mobile.codex.composer.desktopNativeQueue_reason_actionUnresolved");
    default:
      return null;
  }
}
