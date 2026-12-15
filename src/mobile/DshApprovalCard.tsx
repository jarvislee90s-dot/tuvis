import { useRef, useState, type ReactNode } from "react";
import i18n from "@/i18n";
import InteractiveCard from "./InteractiveCard";
import PagedDetail from "./PagedDetail";
import { decideDshApproval, type DshLiveApproval } from "./api";

type RecordedApproval = {
  callId?: string;
  tool?: string | null;
  args?: string | null;
  sandboxPermission?: string | null;
  fullAccess: boolean;
};

type LiveSnapshot = {
  instanceId: string;
  sessionId: string;
  generation: number;
  items: DshLiveApproval[];
};

function ExecutionDecision({ live, item }: { live: LiveSnapshot; item: DshLiveApproval }) {
  const claimed = useRef(false);
  const [status, setStatus] = useState<"sending" | "decisionSubmitted" | "decisionUnknown" | null>(
    null
  );
  async function decide(decision: "allowed-once" | "rejected") {
    if (claimed.current) return;
    claimed.current = true;
    setStatus("sending");
    try {
      await decideDshApproval({
        instanceId: live.instanceId,
        sessionId: live.sessionId,
        generation: live.generation,
        eventId: item.eventId,
        callId: item.callId,
        decision,
      });
      setStatus("decisionSubmitted");
    } catch {
      setStatus("decisionUnknown");
    }
  }
  if (status)
    return (
      <p role="status" className="text-xs">
        {i18n.t(status === "sending" ? "mobile.composer.sending" : `mobile.dshQuestions.${status}`)}
      </p>
    );
  return (
    <div className="mt-2 grid gap-1">
      <button type="button" className="approval-choice" onClick={() => void decide("rejected")}>
        {i18n.t("mobile.dshQuestions.reject")}
      </button>
      <button type="button" className="approval-choice" onClick={() => void decide("allowed-once")}>
        {i18n.t("mobile.dshQuestions.allowOnce")}
      </button>
    </div>
  );
}

function matchExecution(row: RecordedApproval, rows: RecordedApproval[], live: LiveSnapshot) {
  if (!row.callId || row.tool !== "bash") return null;
  if (rows.filter((other) => other.callId === row.callId).length !== 1) return null;
  const matches = live.items.filter((item) => item && item.callId === row.callId);
  if (matches.length !== 1) return null;
  const [item] = matches;
  if (typeof item.eventId !== "string" || !item.eventId.trim() || item.toolName !== row.tool)
    return null;

  const scope = row.sandboxPermission;
  if (scope !== "danger-full-access" && scope !== "workspace-write") return null;
  if (
    item.sandboxPermission !== scope ||
    item.fullAccess !== row.fullAccess ||
    row.fullAccess !== (scope === "danger-full-access")
  )
    return null;

  try {
    const args = JSON.parse(row.args ?? "");
    if (
      typeof args?.command !== "string" ||
      !args.command.trim() ||
      args.sandbox_permissions !== scope
    )
      return null;
    return item;
  } catch {
    return null;
  }
}

// 只有转写和实时请求逐项唯一对应、且命令可见时才呈现写入口。无绑定时保留控制台。
export default function DshApprovalCard({
  rows,
  live,
  consoleAction,
}: {
  rows: RecordedApproval[];
  live: LiveSnapshot | null;
  consoleAction: ReactNode;
}) {
  return (
    <InteractiveCard
      tone="approve"
      testId="dsh-approval-card"
      title={i18n.t("mobile.approve.waiting")}
      actions={consoleAction}
    >
      {rows.map((row, index) => {
        const scope = row.sandboxPermission ?? (row.fullAccess ? "danger-full-access" : null);
        const item = live && matchExecution(row, rows, live);
        return (
          <div key={row.callId ?? index} className="mt-2 break-words">
            <strong>
              {row.tool}
              {scope && " · " + scope}
            </strong>
            {row.args && <PagedDetail text={row.args} />}
            {live && item ? (
              <ExecutionDecision
                key={JSON.stringify([live.instanceId, live.sessionId, item.eventId])}
                live={live}
                item={item}
              />
            ) : (
              <p className="text-xs text-[var(--mut)]">
                {i18n.t("mobile.dshQuestions.consoleOnly")}
              </p>
            )}
          </div>
        );
      })}
    </InteractiveCard>
  );
}
