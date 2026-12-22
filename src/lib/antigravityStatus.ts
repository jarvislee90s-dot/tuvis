/** 待介入的具体原因只认后端白名单枚举。未知值沿用通用状态，不展示原始错误。 */
const reasonKeys = {
  tool_confirmation_pending: "approval",
  plan_reviewing: "plan",
  question_pending: "question",
  waiting_for_user: "input",
  stop_interrupted: "interrupted",
  stop_cancelled: "cancelled",
  stop_error: "error",
  stop_limit: "limit",
} as const;

export function antigravityStatusKey(session: {
  agentType: string;
  status: string;
  statusReason?: string | null;
  statusUncertain?: boolean;
}): string | null {
  const child = session.statusReason?.startsWith("subagent_");
  const reason = child ? session.statusReason?.slice("subagent_".length) : session.statusReason;
  if (
    session.agentType !== "antigravity" ||
    session.status !== "waiting" ||
    session.statusUncertain ||
    !reason ||
    !Object.prototype.hasOwnProperty.call(reasonKeys, reason)
  )
    return null;
  const prefix = child ? "sessions.antigravitySubagent." : "sessions.antigravityStatus.";
  return prefix + reasonKeys[reason as keyof typeof reasonKeys];
}
