import type { PendingAttachment } from "../attachments";
import { useSyncExternalStore } from "react";
import { subscribePairingEpoch } from "../pairing-epoch";

// 仅进程内保存最近 32 个原窗口的草稿。编辑即切断旧动作关联，即使改回同文。
type LocalDraft = {
  items: PendingAttachment[];
  windowKey: string;
  text: string;
  objectIds: string[];
  actionId?: string;
};
const drafts = new Map<string, LocalDraft>();
const listeners = new Set<() => void>();
function notify() {
  for (const listener of listeners) listener();
}
function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}
export function clearDrafts() {
  drafts.clear();
  notify();
}
subscribePairingEpoch(clearDrafts);
export function useDraft(windowKey: string, viewId?: string, form: "cli" | "app" = "cli") {
  const key = JSON.stringify([form, windowKey, viewId]);
  const draft = useSyncExternalStore(subscribe, () => drafts.get(key));
  function update(text: string, actionId?: string, items = drafts.get(key)?.items ?? []) {
    if (actionId) items = items.map((f, index) => ({ ...f, submitted: { actionId, index } }));
    const objectIds = items.flatMap((f) => (f.objectId ? [f.objectId] : []));
    drafts.delete(key);
    drafts.set(key, { items, windowKey, text, objectIds, actionId });
    if (drafts.size > 32) drafts.delete(drafts.keys().next().value!);
    notify();
  }
  return {
    items: draft?.items ?? [],
    draft: draft?.text ?? "",
    objectIds: draft?.objectIds ?? [],
    snapshot: () => drafts.get(key),
    update,
    confirmed: (actionId: string) => {
      const item = drafts.get(key);
      if (!item) return;
      if (item.actionId === actionId) {
        drafts.delete(key);
        notify();
      } else if (item.items.some((f) => f.submitted?.actionId === actionId)) {
        // 用户仍可以继续编辑文字，原动作已使用的附件不能进入下一稿。
        update(
          item.text,
          undefined,
          item.items.filter((f) => f.submitted?.actionId !== actionId)
        );
      }
    },
  };
}
