import { confirmCheckScope } from "./markers";
import { restoreChecks, clearPendingDrafts } from "./pendingDrafts";
import { useLayoutEffect, useRef, useState } from "react";
import { currentPairingEpoch } from "../pairing-epoch";
import { fetchAgyView, revoked, type ControlView } from "./api";

// 正文换代时立即撤销写资格，保留同会话的展示树直到新票到达。
export function useControlView(
  declaration: ControlView | undefined,
  epoch: number,
  expire: () => void
) {
  const [result, setResult] = useState<{ source: ControlView; view: ControlView; epoch: number }>();
  const blurred = useRef(false);
  useLayoutEffect(() => {
    const blur = () => {
      blurred.current = true;
      setResult(undefined);
    };
    const focus = () => {
      blurred.current = false;
    };
    window.addEventListener("blur", blur);
    window.addEventListener("focus", focus);
    return () => {
      window.removeEventListener("blur", blur);
      window.removeEventListener("focus", focus);
    };
  }, []);
  useLayoutEffect(() => {
    if (
      !declaration ||
      blurred.current ||
      document.hidden ||
      !navigator.onLine ||
      epoch !== currentPairingEpoch()
    ) {
      setResult(undefined);
      return;
    }
    const { hostId, sessionId, form } = declaration;
    const request = new AbortController();
    const valid = () =>
      !request.signal.aborted && !blurred.current && epoch === currentPairingEpoch();
    const invalidate = () => {
      request.abort();
      setResult(undefined);
    };
    const timeout = setTimeout(invalidate, 8000);
    // 票据由桌面签发，有效期 90 秒。以发起读取为起点，避免网络延迟延长停止或插队资格。
    const started = Date.now();
    let expiry: ReturnType<typeof setTimeout> | undefined;
    document.addEventListener("visibilitychange", invalidate);
    window.addEventListener("blur", invalidate);
    fetchAgyView(hostId, sessionId, request.signal)
      .then((view) => {
        if (!valid()) return;
        if (view.hostId !== hostId || view.sessionId !== sessionId || view.form !== form)
          return invalidate();
        if (
          !Array.isArray(view.allowed) ||
          (view.binding !== undefined && typeof view.binding !== "string") ||
          (view.currentMode !== undefined && typeof view.currentMode !== "string") ||
          (view.modeRevision !== undefined && typeof view.modeRevision !== "string") ||
          (view.modes !== undefined &&
            (!Array.isArray(view.modes) || !view.modes.every((m) => typeof m === "string")))
        )
          return invalidate();
        const p = view.pending;
        if (
          p &&
          (!["questions", "permission", "plan"].includes(p.type) ||
            ![p.turn, p.id, p.revision].every((id) => typeof id === "string" && !!id.trim()) ||
            typeof p.summary !== "string" ||
            p.turn !== view.turn)
        )
          return invalidate();
        if (view.allowed.includes("stop") || view.allowed.includes("steer")) {
          view.ticketDeadline = started + 90000;
          const remaining = view.ticketDeadline - Date.now();
          if (remaining <= 0) return invalidate();
          expiry = setTimeout(invalidate, remaining);
        }
        if (confirmCheckScope(view.checkScope)) clearPendingDrafts();
        restoreChecks(epoch, view);
        setResult({ source: declaration, view, epoch });
      })
      .catch((error) => {
        if (valid()) {
          invalidate();
          if (revoked(error)) expire();
        }
      })
      .finally(() => clearTimeout(timeout));
    return () => {
      request.abort();
      clearTimeout(expiry);
      clearTimeout(timeout);
      document.removeEventListener("visibilitychange", invalidate);
      window.removeEventListener("blur", invalidate);
    };
  }, [declaration, epoch, expire]);
  const display =
    declaration &&
    result?.epoch === epoch &&
    result.source.hostId === declaration.hostId &&
    result.source.sessionId === declaration.sessionId &&
    result.source.form === declaration.form
      ? result.view
      : undefined;
  return { display, control: result?.source === declaration ? display : undefined };
}
