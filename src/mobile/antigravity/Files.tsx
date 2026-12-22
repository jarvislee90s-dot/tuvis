import { Paperclip } from "lucide-react";
import { useLayoutEffect, useRef, useState } from "react";
import i18n from "@/i18n";
import { uploadAttachment } from "../api";
import { currentPairingEpoch, subscribePairingEpoch } from "../pairing-epoch";
import { newAttachmentId, MAX_ATTACHMENT_BYTES, type PendingAttachment } from "../attachments";
import type { useDraft } from "./drafts";
import type { ControlView } from "./api";

export default function Files({
  view,
  choosing,
  setChoosing,
  viewId,
  epoch,
  local,
  enabled,
  button,
}: {
  view: ControlView;
  choosing: boolean;
  setChoosing: (value: boolean) => void;
  viewId: string;
  epoch: number;
  local: ReturnType<typeof useDraft>;
  enabled: boolean;
  button: string;
}) {
  // 系统选择器可能跨过失焦、隐藏和换票。选择只留在当前物理视图的组件内。
  const selection = useRef<File[] | null>(null);
  const requests = useRef(new Map<string, AbortController>());
  const [overflow, setOverflow] = useState(false);
  const running = useRef(0);
  const waiting = useRef<Array<(bindingToken?: string) => Promise<void>>>([]);
  const starts = useRef<number[]>([]);
  const timerRef = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const grant = useRef<string | undefined>(undefined);
  function pump() {
    clearTimeout(timerRef.current);
    while (waiting.current.length && running.current < 2 && grant.current) {
      const now = Date.now();
      starts.current = starts.current.filter((at) => now - at < 10000);
      // 设备每十秒最多二十次动作。给正文和队列编辑预留额度。
      if (starts.current.length >= 16) {
        timerRef.current = setTimeout(pump, Math.max(1, 10001 + starts.current[0] - now));
        return;
      }
      starts.current.push(now);
      running.current++;
      void waiting.current.shift()!(grant.current).finally(() => {
        running.current--;
        pump();
      });
    }
  }
  useLayoutEffect(() => {
    grant.current = enabled ? view.binding : undefined;
    if (view.binding && (!enabled || !view.allowed.includes("attach"))) {
      // 明确失去附件资格时结束尚未启动的条目，避免下次换票后补传。
      if (!view.allowed.includes("attach")) {
        for (const pending of waiting.current.splice(0)) void pending(undefined);
      }
      selection.current = null;
      setChoosing(false);
    } else if (
      selection.current &&
      enabled &&
      view.binding &&
      !document.hidden &&
      navigator.onLine
    ) {
      const files = selection.current;
      selection.current = null;
      setChoosing(false);
      add(files);
    }
    pump();
  });

  const { snapshot, update, items } = local;
  useLayoutEffect(() => {
    const controllers = requests.current;
    const stop = () => {
      clearTimeout(timerRef.current);
      selection.current = null;
      setChoosing(false);
      grant.current = undefined;
      waiting.current = [];
      for (const ctrl of controllers.values()) ctrl.abort();
      controllers.clear();
    };
    const unsub = subscribePairingEpoch(stop);
    return () => {
      unsub();
      stop();
      const draft = snapshot();
      if (draft?.items.some((f) => f.status === "uploading"))
        update(
          draft.text,
          undefined,
          draft.items.map((f) => (f.status === "uploading" ? { ...f, status: "failed" } : f))
        );
    };
    // 组件按物理目标和代际挂载，回调只从该键读取最新占位。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  useLayoutEffect(() => {
    for (const [id, ctrl] of requests.current)
      if (!items.some((f) => f.id === id)) {
        ctrl.abort();
        requests.current.delete(id);
      }
    const next = Math.min(
      ...items.filter((f) => f.status === "ready" && f.expiresAt).map((f) => f.expiresAt!)
    );
    if (!Number.isFinite(next)) return;
    const timer = setTimeout(
      () => {
        const d = snapshot();
        if (d)
          update(
            d.text,
            d.actionId,
            d.items.map((f) =>
              f.expiresAt && f.expiresAt <= Date.now() ? { ...f, status: "failed" } : f
            )
          );
      },
      Math.max(0, next - Date.now())
    );
    return () => clearTimeout(timer);
  }, [items, snapshot, update]);
  function add(files: File[]) {
    if (
      !enabled ||
      !view.binding ||
      epoch !== currentPairingEpoch() ||
      !navigator.onLine ||
      document.hidden
    )
      return;
    const before = snapshot();
    if ((before?.items.length ?? 0) + files.length > 32) {
      setOverflow(true);
      return;
    }
    setOverflow(false);
    const slots: PendingAttachment[] = files.map((file) => ({
      id: newAttachmentId(),
      name: file.name,
      isImage: false,
      status: file.size > MAX_ATTACHMENT_BYTES ? "failed" : "uploading",
      total: file.size,
    }));
    update(before?.text ?? "", undefined, [...(before?.items ?? []), ...slots]);

    slots.forEach((slot, index) => {
      if (slot.status === "failed") return;
      const file = files[index],
        ctrl = new AbortController();
      requests.current.set(slot.id, ctrl);
      const patch = (changes: Partial<PendingAttachment>) => {
        const d = snapshot();
        if (
          epoch !== currentPairingEpoch() ||
          ctrl.signal.aborted ||
          requests.current.get(slot.id) !== ctrl ||
          !d?.items.includes(slot)
        )
          return;
        const next = { ...slot, ...changes };
        update(
          d.text,
          undefined,
          d.items.map((f) => (f === slot ? next : f))
        );
        slot = next;
      };
      waiting.current.push(async (bindingToken) => {
        if (
          ctrl.signal.aborted ||
          !snapshot()?.items.includes(slot) ||
          epoch !== currentPairingEpoch()
        )
          return;
        if (!bindingToken || document.hidden || !navigator.onLine) {
          patch({ status: "failed" });
          requests.current.delete(slot.id);
          return;
        }
        const started = Date.now();
        await uploadAttachment(view.sessionId, file, {
          identity: { agentType: "antigravity", expectedHostId: view.hostId },
          context: { route: "antigravity_cli", bindingToken },
          signal: ctrl.signal,
          onProgress: (loaded) => patch({ loaded }),
        })
          .then((r) => {
            if (
              !r ||
              r.viewId !== viewId ||
              typeof r.objectId !== "string" ||
              !r.objectId.trim() ||
              typeof r.path !== "string" ||
              !r.path.trim() ||
              r.size !== file.size ||
              typeof r.isImage !== "boolean"
            )
              throw Error();
            patch({
              excludeWarning: r.excludeWarning,
              objectId: r.objectId,
              path: r.path,
              isImage: r.isImage,
              name: r.path.split(/[\\/]/).pop()!,
              status: "ready",
              expiresAt: started + 600000,
            });
          })
          .catch(() => patch({ status: "failed" }))
          .finally(() => requests.current.delete(slot.id));
      });
    });
    pump();
  }
  return (
    <>
      {(enabled || choosing) && (
        <label className={enabled ? "block py-1 text-xs focus-within:outline" : "hidden"}>
          {i18n.t("mobile.antigravity.fileHint")}
          <span className={button + " mt-1 flex w-fit items-center gap-1"}>
            <Paperclip size={16} aria-hidden />
            {i18n.t("mobile.antigravity.addFiles")}
          </span>
          <input
            className="sr-only"
            aria-label={i18n.t("mobile.antigravity.addFiles")}
            type="file"
            multiple
            onClick={() => {
              if (enabled) setChoosing(true);
            }}
            ref={(input) => {
              if (!input) return;
              const cancel = () => {
                selection.current = null;
                setChoosing(false);
              };
              input.addEventListener("cancel", cancel);
              return () => input.removeEventListener("cancel", cancel);
            }}
            onChange={(e) => {
              const files = Array.from(e.currentTarget.files ?? []);
              if (files.length === 0) {
                setChoosing(false);
              } else if (enabled && !document.hidden && navigator.onLine) {
                setChoosing(false);
                add(files);
              } else if (choosing && epoch === currentPairingEpoch()) {
                selection.current = files;
              }
              e.currentTarget.value = "";
            }}
          />
        </label>
      )}
      {(overflow || items.length > 32) && (
        <div role="alert">{i18n.t("mobile.antigravity.fileHint")}</div>
      )}
      {items.map((f) => (
        <div key={f.id} className="flex min-w-0 items-center gap-2 text-xs">
          <span className="min-w-0 flex-1 break-all">
            {f.excludeWarning && (
              <span role="alert" className="block">
                {i18n.t("mobile.openCodeNative.composer.excludeWarning")}
              </span>
            )}
            {f.name}{" "}
            {f.status === "uploading" ? (
              <progress className="max-w-full" max={f.total || 1} value={f.loaded ?? 0} />
            ) : f.status === "failed" ? (
              i18n.t("mobile.antigravity.reselect")
            ) : null}
          </span>
          <button
            className={button}
            aria-label={i18n.t("mobile.antigravity.removeFile", { name: f.name })}
            onClick={() => {
              requests.current.get(f.id)?.abort();
              const d = snapshot();
              if (d)
                update(
                  d.text,
                  undefined,
                  d.items.filter((item) => item.id !== f.id)
                );
              setOverflow(false);
            }}
          >
            ×
          </button>
        </div>
      ))}
    </>
  );
}
