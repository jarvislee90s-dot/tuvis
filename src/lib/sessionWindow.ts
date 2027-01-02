import type { Session } from "@/types/session";

export type SessionKey = { id: string; agentType: string; windowIdentity?: string };

/** 原窗只用发布时的身份。切换 SID 时，旧卡的暂离和通知都不得跟随。 */
export function openCodeWindowKey(s: SessionKey): string | undefined {
  return s.agentType === "opencode" && s.windowIdentity
    ? `opencode:${s.windowIdentity}:${s.id}`
    : undefined;
}

export function hasKnownStatus(s: Session): boolean {
  return s.agentType !== "opencode" || (!s.windowDisconnected && s.runtimeStateKnown !== false);
}

function isOpenCodeWindow(s: Session): boolean {
  return s.agentType === "opencode" && !!s.windowIdentity?.trim();
}

/** 仅用于活跃看板及原窗题头。其它行的回退仍由各展示入口决定。 */
export function displaySessionTitle(s: Session, t: (key: string) => string): string | null {
  return isOpenCodeWindow(s) && !s.title?.trim() ? t("sessions.titleUnknown") : s.title;
}

export function displaySessionSummary(s: Session, t: (key: string) => string): string | null {
  if (!isOpenCodeWindow(s) || s.lastMessage?.trim()) return s.lastMessage;
  if (s.summaryState === "empty" && !s.windowDisconnected) return t("sessions.noMessage");
  if (s.summaryState === "noText") return t("sessions.summaryNoText");
  return t("sessions.summaryUnknown");
}

/** 只比较本批卡的原窗身份，不据此判断是否共享上游或有写权限。 */
export function openCodeMultiWindowIds(sessions: readonly SessionKey[]): Set<string> {
  const first = new Map<string, string>();
  const multiple = new Set<string>();
  for (const { agentType, id, windowIdentity } of sessions) {
    if (agentType !== "opencode" || !id.trim() || !windowIdentity?.trim()) continue;
    if (!first.has(id)) first.set(id, windowIdentity);
    else if (first.get(id) !== windowIdentity) multiple.add(id);
  }
  return multiple;
}

export function hasOpenCodeWindowPid(session: Session): boolean {
  return isOpenCodeWindow(session) && Number.isSafeInteger(session.pid) && session.pid > 0;
}
