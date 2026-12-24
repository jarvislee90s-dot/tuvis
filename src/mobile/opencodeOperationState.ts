export type OperationDecision = {
  compatibility: "supported" | "unsupported" | "unknown";
  allowed: boolean;
  reasonCode?: string | null;
};

export function operationState(
  decision: OperationDecision | undefined,
  applicable: boolean,
  ready: boolean
): "hidden" | "disabled" | "enabled" {
  if (!applicable || decision?.compatibility !== "supported") return "hidden";
  return decision.allowed && ready ? "enabled" : "disabled";
}

export function revisionHeaders(
  revision?: string,
  object?: string,
  row?: string
): Record<string, string> {
  const headers: Record<string, string> = {};
  if (revision) headers["x-opencode-capability-revision"] = revision;
  if (object) headers["x-opencode-object-revision"] = object;
  if (row) headers["x-opencode-outbox-row-revision"] = row;
  return headers;
}
