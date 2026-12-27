// 与 Rust wire::OperationDecision 对齐。诊断从不赋权，只能否决与票据冲突的响应。
export const operationKeys = [
  "send",
  "queue",
  "manageQueue",
  "attach",
  "stop",
  "steer",
  "mode",
  "approve",
  "reject",
  "answer",
  "acceptPlan",
  "returnPlan",
] as const;
export type OperationKey = (typeof operationKeys)[number];
export const sendStates = [
  "unpaired",
  "takeover_disabled",
  "config_incomplete",
  "window_unverified",
  "body_only",
  "device_unauthorized",
  "action_pending",
  "window_busy",
  "ready",
] as const;
export type SendState = (typeof sendStates)[number];
const recoveries = [
  "none",
  "recheck",
  "setup",
  "authorize",
  "wait",
  "verify_action",
  "original_tool",
] as const;
const reasons = [
  "ready",
  "takeover_disabled",
  "config_incomplete",
  "config_stale",
  "install_unknown",
  "config_root_unverified",
  "frame_invalid",
  "turn_unknown",
  "root_changed",
  "birth_changed",
  "multiple_owners",
  "scan_incomplete",
  "contract_unknown",
  "contract_incompatible",
  "image_unverified",
  "peer_unverified",
  "window_not_connected",
  "launch_unverified",
  "magpie_standalone",
  "service_not_started",
  "service_starting",
  "service_unreachable",
  "service_changed",
  "service_unverified",
  "auth_timeout",
  "auth_rejected",
  "probe_timeout",
  "window_unverified",
  "send_channel_missing",
  "dev_test_required",
  "action_pending",
  "window_busy",
  "permit_busy",
  "decision_pending",
  "provider_missing",
  "object_unverified",
  "check_required",
  "worker_failed",
  "record_untrusted",
  "listener_missing",
  "listener_version_mismatch",
  "statusline_missing",
  "statusline_custom",
  "shared_unset",
] as const;
export type OperationDecision = {
  availability: "ready" | "blocked" | "unknown" | "needs_check";
  reasonCode: (typeof reasons)[number];
  recovery: (typeof recoveries)[number];
  generationRef: string;
};
export type OperationStatus = Partial<Record<OperationKey, OperationDecision>>;
export function validDraftScope(value: unknown): value is string {
  return typeof value === "string" && /^[a-f0-9]{64}$/.test(value);
}

export function parseOperations(raw: unknown, readOnly = false): OperationStatus | undefined {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return;
  const result: OperationStatus = {};
  for (const key of operationKeys) {
    if (!Object.prototype.hasOwnProperty.call(raw, key)) continue;
    const op = (raw as OperationStatus)[key];
    if (
      !op ||
      typeof op !== "object" ||
      !["ready", "blocked", "unknown", "needs_check"].includes(op.availability) ||
      !reasons.includes(op.reasonCode) ||
      !recoveries.includes(op.recovery) ||
      (op.reasonCode === "window_not_connected" && op.recovery !== "setup") ||
      ((op.reasonCode === "launch_unverified" || op.reasonCode === "magpie_standalone") &&
        op.recovery !== "original_tool") ||
      typeof op.generationRef !== "string" ||
      !/^[a-zA-Z0-9_-]{1,64}$/.test(op.generationRef)
    )
      return;
    const ready = op.availability === "ready";
    if (
      (readOnly && ready) ||
      ready !== (op.reasonCode === "ready") ||
      ready !== (op.recovery === "none")
    )
      return;
    result[key] = {
      availability: op.availability,
      reasonCode: op.reasonCode,
      recovery: op.recovery,
      generationRef: op.generationRef,
    };
  }
  return result;
}
