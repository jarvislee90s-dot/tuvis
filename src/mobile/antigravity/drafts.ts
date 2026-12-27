import type { PendingAttachment } from "../attachments";
import { useSyncExternalStore } from "react";
import { subscribePairingEpoch } from "../pairing-epoch";

// 仅进程内保存最近 32 个原窗口的草稿。编辑即切断旧动作关联，即使改回同文。
// 已签发的稳定投影、旧协议物理身份与本页弱身份使用互斥的键空间。
export type DraftScope = { original: string } | { page: number } | string;
let serial = 0;
export const newPageScope = () => ({ page: ++serial });
type LocalDraft = {
  revision: number;
  attachmentView?: string;
  items: PendingAttachment[];
  windowKey: string;
  text: string;
  objectIds: string[];
  actionId?: string;
  submission?: { owner: string; actionId: string; revision: number };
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
export function useDraft(
  windowKey: string,
  scope?: DraftScope,
  form: "cli" | "app" = "cli",
  attachmentView?: string,
  actionOwner = JSON.stringify([form, windowKey, scope])
) {
  const key = JSON.stringify([form, windowKey, scope]);
  const draft = useSyncExternalStore(subscribe, () => drafts.get(key));
  function update(text: string, actionId?: string, items = drafts.get(key)?.items ?? []) {
    if (actionId) items = items.map((f, index) => ({ ...f, submitted: { actionId, index } }));
    const objectIds = items.flatMap((f) => (f.objectId ? [f.objectId] : []));
    const previous = drafts.get(key);
    const revision = (previous?.revision ?? 0) + (actionId ? 0 : 1);
    const submission =
      actionId && actionId !== previous?.submission?.actionId
        ? { owner: actionOwner, actionId, revision }
        : previous?.submission;
    drafts.delete(key);
    drafts.set(key, {
      revision,
      submission,
      items,
      attachmentView: items.length ? (attachmentView ?? draft?.attachmentView) : undefined,
      windowKey,
      text,
      objectIds,
      actionId,
    });
    if (drafts.size > 32) drafts.delete(drafts.keys().next().value!);
    notify();
  }
  return {
    revision: draft?.revision ?? 0,
    items: draft?.items ?? [],
    draft: draft?.text ?? "",
    objectIds: draft?.objectIds ?? [],
    snapshot: () => drafts.get(key),
    update,
    confirmed: (actionId: string) => {
      // 按原请求身份定位提交时的草稿。核对可以发生在同会话的新根，不能改写当前稿。
      for (const [original, item] of drafts) {
        const sent = item.submission;
        if (sent?.owner !== actionOwner || sent.actionId !== actionId) continue;
        if (item.actionId === actionId && sent.revision === item.revision) {
          drafts.delete(original);
        } else {
          // 同文重编仍是新稿，原动作已经使用的附件则需从下一稿移除。
          const items = item.items.filter((f) => f.submitted?.actionId !== actionId);
          drafts.set(original, {
            ...item,
            submission: undefined,
            items,
            objectIds: items.flatMap((f) => (f.objectId ? [f.objectId] : [])),
          });
        }
        notify();
        return;
      }
    },
  };
}
