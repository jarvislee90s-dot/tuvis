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
        const matches = live?.items.filter((item) => item && item.callId === row.callId);
        const item = matches?.length === 1 ? matches[0] : null;
        const scope = row.sandboxPermission ?? (row.fullAccess ? "danger-full-access" : null);
        let valid = false;
        try {
          const args = JSON.parse(row.args ?? "");
          valid =
            typeof args?.command === "string" &&
            args.command.trim() !== "" &&
            args.sandbox_permissions === scope;
        } catch {
          /* 参数不可核实时保留只读。 */
        }
        const writable =
          live &&
          item &&
          typeof item.eventId === "string" &&
          item.eventId.trim() &&
          row.callId &&
          rows.filter((x) => x.callId === row.callId).length === 1 &&
          row.tool === "bash" &&
          item.toolName === row.tool &&
          (scope === "danger-full-access" || scope === "workspace-write") &&
          row.sandboxPermission === scope &&
          item.sandboxPermission === row.sandboxPermission &&
          item.fullAccess === row.fullAccess &&
          row.fullAccess === (scope === "danger-full-access") &&
          valid;
        return (
          <div key={row.callId ?? index} className="mt-2 break-words">
            <strong>
              {row.tool}
              {scope && " · " + scope}
            </strong>
            {row.args && <PagedDetail text={row.args} />}
            {writable && live && item ? (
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
