import { useLayoutEffect, useRef } from "react";
import i18n from "@/i18n";
import type { PublicNativeView } from "./opencodeNativeApi";

export interface PreviousDispatch {
  notice: string;
  revision?: string;
  confirm: (message: string) => boolean;
}

// 仅本帧的确认可用。弹窗中切窗、换绑定、更新视图或编辑草稿均使原点击失效。
// 只在确认期间占用 ref，不创建新的持久锁，也不缓存服务端授予的修订。
export function usePreviousDispatch(
  view: PublicNativeView | null,
  ready: boolean
): PreviousDispatch | undefined {
  const active = useRef(false);
  const confirming = useRef(false);
  const frame = useRef(0);
  useLayoutEffect(() => {
    active.current = true;
    frame.current++;
    return () => {
      active.current = false;
    };
  });
  const reason = view?.previousDispatchReason;
  const revision = view?.previousDispatchRevision;
  if (reason == null && revision == null) return undefined;
  const ownerRequired = reason === "previous_dispatch_owner_required";
  const revoked = reason === "previous_dispatch_revoked";
  const offered =
    (reason === "previous_dispatch_waiting" || revoked) &&
    ready &&
    view?.complete &&
    !view.pending.length &&
    !view.pendingUnavailable &&
    !view.permissionsUnavailable &&
    !view.formsUnavailable &&
    (view.runtimeState === "idle" || view.runtimeState.startsWith("idle:")) &&
    view.capabilityRevision?.trim() &&
    revision &&
    revision.trim() === revision;
  const notice = i18n.t(
    ownerRequired
      ? "mobile.openCodeNative.previous.owner"
      : !offered
        ? "mobile.openCodeNative.previous.check"
        : revoked
          ? "mobile.openCodeNative.previous.revoked"
          : "mobile.openCodeNative.previous.waiting"
  );
  return {
    notice,
    revision: offered ? revision : undefined,
    confirm(message) {
      if (!offered || !active.current || confirming.current) return false;
      const current = frame.current;
      confirming.current = true;
      try {
        return (
          window.confirm(notice + "\n\n" + message) && active.current && current === frame.current
        );
      } finally {
        confirming.current = false;
      }
    },
  };
}
