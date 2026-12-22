import { ApiError } from "../api";
import { useLayoutEffect, useRef, useState } from "react";
import { currentPairingEpoch, subscribePairingEpoch } from "../pairing-epoch";
import {
  actionSizeError,
  getAgyReceipt,
  ownsReceipt,
  revoked,
  sendAgy,
  type ActionRequest,
  type Receipt,
} from "./api";
import { newActionId } from "../codexIpcApi";

import { prefix, remember, recall, clearAgyMarkers } from "./markers";
let watching = false;
function watchPairing() {
  if (watching) return;
  watching = true;
  subscribePairingEpoch(clearAgyMarkers);
}

type Props = {
  form?: "cli" | "app";
  viewId: string;
  queueOnly: boolean;
  objectIds: string[];
  host: string;
  sid: string;
  epoch: number;
  active: boolean;
  expire: () => void;
  refresh: () => void;
  confirmed: (id: string) => void;
  submitted: (id: string) => void;
  invalid: (id: string, index: number) => void;
};
// 调用方按原目标和配对代际挂载。每次确认只产生一个动作，后续只允许查原动作。
export function useAction({
  form = "cli",
  viewId,
  queueOnly,
  objectIds,
  host,
  sid,
  epoch,
  active,
  expire,
  refresh,
  confirmed,
  submitted,
  invalid,
}: Props) {
  const key = prefix + JSON.stringify([host, sid, form, "send", viewId]);
  const legacy = form === "cli" ? prefix + JSON.stringify([host, sid, "cli", "send"]) : undefined;
  const pendingKey = () => (recall(key) ? key : (legacy ?? key));
  const [state, setState] = useState<Receipt["state"]>();
  useLayoutEffect(() => {
    if (state !== "queued") return;
    const timer = setTimeout(() => setState(undefined), 2500);
    return () => clearTimeout(timer);
  }, [state]);
  const [loading, setLoading] = useState(false);
  const lock = useRef<AbortController | null>(null);
  const mounted = useRef(false);
  const current = () =>
    mounted.current && epoch === currentPairingEpoch() && navigator.onLine && !document.hidden;
  async function execute(req?: ActionRequest) {
    if (!current() || !active || lock.current) return;
    if (req && actionSizeError(req)) return;
    const source = req ? key : pendingKey();
    const saved = recall(pendingKey());
    if (req && saved) return;
    const actionId = req?.actionId ?? saved;
    if (!actionId) return;
    const controller = new AbortController();
    lock.current = controller;
    setLoading(true);
    if (req) {
      remember(key, actionId);
      submitted(actionId);
      setState("checking");
    }
    const valid = () => lock.current === controller && current() && recall(source) === actionId;
    const finish = () => {
      lock.current = null;
      setLoading(false);
    };
    const timer = setTimeout(() => {
      if (lock.current === controller) {
        controller.abort();
        finish();
        setState("unknown");
      }
    }, 15000);
    try {
      const receipt = req
        ? await sendAgy(req, controller.signal).catch((error: unknown) => {
            if (
              !valid() ||
              req.kind !== "send" ||
              !req.objectIds.length ||
              !(error instanceof ApiError) ||
              (error.status !== 409 && (error.status !== 403 || revoked(error)))
            )
              throw error;
            // HTTP 拒绝本身不证明未发。只读查询原动作，确认后才标注需要重选的对象。
            return getAgyReceipt(host, sid, actionId, controller.signal);
          })
        : await getAgyReceipt(host, sid, actionId, controller.signal);
      if (!valid()) return;
      if (
        !ownsReceipt(
          { expectedHostId: host, sessionId: sid, actionId },
          receipt,
          epoch,
          currentPairingEpoch()
        )
      ) {
        setState("unknown");
        return;
      }
      // 旧版动作不带物理身份。仅按原 ID 查结论，不将旧确认、重试或核销移交当前视图。
      if (legacy && source === legacy) {
        if (["applied", "queued", "notSent", "takenBack", "retracted"].includes(receipt.state)) {
          remember(legacy);
          setState(undefined);
        } else setState("unknown");
        return;
      }
      if (receipt.state === "notSent" && typeof receipt.invalidAttachment === "number")
        invalid(actionId, receipt.invalidAttachment);
      setState(receipt.state);
      if (["applied", "queued", "notSent", "takenBack", "retracted"].includes(receipt.state)) {
        remember(key);
        if (receipt.state !== "notSent") {
          confirmed(actionId);
          refresh();
        }
      }
    } catch (error) {
      if (!valid()) return;
      setState("unknown");
      if (revoked(error)) {
        remember(key);
        expire();
      } else if (req) refresh();
    } finally {
      clearTimeout(timer);
      if (lock.current === controller) finish();
    }
  }
  useLayoutEffect(() => {
    watchPairing();
    mounted.current = true;
    return () => {
      mounted.current = false;
      lock.current?.abort();
      lock.current = null;
    };
  }, []);
  useLayoutEffect(() => {
    if (!active) {
      lock.current?.abort();
      lock.current = null;
      setLoading(false);
      return;
    }
    if (recall(pendingKey())) {
      setState("unknown");
      void execute();
    }
    // 只在重新取得可信声明时恢复一次，普通刷新不轮询回执。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [active, key]);
  function message(binding: string, text: string, actionId: string): ActionRequest {
    return {
      expectedHostId: host,
      sessionId: sid,
      binding,
      actionId,
      kind: "send",
      text,
      objectIds,
      ...(queueOnly ? { queueOnly: true } : {}),
    };
  }
  return {
    state,
    loading,
    hasPendingSend: () => !!recall(pendingKey()),
    // 预检用与 newActionId 同长的 UUID，不在编辑时分配真实动作。
    sizeError: (binding: string, text: string) =>
      actionSizeError(message(binding, text, "00000000-0000-4000-8000-000000000000")),
    check: () => execute(),
    submit: (binding: string, text: string) => execute(message(binding, text, newActionId())),
  };
}
