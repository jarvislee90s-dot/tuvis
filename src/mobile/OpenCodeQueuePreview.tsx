import { createContext, useContext, useState } from "react";
import { ChevronDown, ChevronRight } from "lucide-react";
import i18n from "@/i18n";
import { queuePreview } from "./queuePreview";

// 只在一个详情面板内互斥。单独渲染的本地队列拥有自己的选择范围。
const PreviewSelection = createContext<{
  selected: symbol | null;
  select: (selection: symbol | null) => void;
} | null>(null);

export function QueuePreviewGroup({
  children,
  standaloneFallback = false,
}: {
  children: React.ReactNode;
  standaloneFallback?: boolean;
}) {
  const parent = useContext(PreviewSelection);
  const [selected, select] = useState<symbol | null>(null);
  if (standaloneFallback && parent) return children;
  return (
    <PreviewSelection.Provider value={{ selected, select }}>{children}</PreviewSelection.Provider>
  );
}

/** 只保存展开状态。正文始终直接取当前行，失效时卸载展开控件。 */
export default function OpenCodeQueuePreview({
  source,
  id,
  position,
  summary,
  text,
  unavailable,
  itemRevision,
  snapshotRevision,
}: {
  source: "inbox" | "outbox";
  id: string;
  position: string;
  summary: string;
  text?: string | null;
  unavailable: boolean;
  itemRevision?: string | null;
  snapshotRevision?: number;
}) {
  const preview = (
    <span
      data-testid={`${source}-preview-${id}`}
      title={summary || undefined}
      className="min-w-0 flex-1 truncate text-start"
    >
      {queuePreview(summary || text || "")}
    </span>
  );
  // 优先采用条目修订；旧投影缺少它时只信本次列表的修订，不能借用另一来源。
  const revision =
    typeof itemRevision === "string" && itemRevision.trim()
      ? itemRevision
      : typeof snapshotRevision === "number" &&
          Number.isSafeInteger(snapshotRevision) &&
          snapshotRevision >= 0
        ? snapshotRevision
        : null;
  if (unavailable || revision === null) return preview;
  const full = typeof text === "string" && !!text.trim();
  return (
    <Disclosure
      key={JSON.stringify([full, revision])}
      position={position}
      full={full}
      contentId={`${source}-content-${id}`}
      content={full ? text : summary}
    >
      {preview}
    </Disclosure>
  );
}

function Disclosure({
  position,
  full,
  contentId,
  content,
  children,
}: {
  position: string;
  full: boolean;
  contentId: string;
  content: string;
  children: React.ReactNode;
}) {
  // 每次挂载分配独立标记。原行消失、修订切换或失效后，即使 ID 重现也无法继承选择。
  const [identity] = useState(() => Symbol());
  const selection = useContext(PreviewSelection);
  if (!selection) return children;
  const expanded = selection.selected === identity;
  const action = expanded
    ? i18n.t("mobile.openCodeNative.outbox.collapseText")
    : full
      ? i18n.t("mobile.openCodeNative.outbox.showText")
      : i18n.t("mobile.openCodeNative.outbox.showSummary");
  const Chevron = expanded ? ChevronDown : ChevronRight;
  return (
    <>
      <button
        type="button"
        aria-expanded={expanded}
        aria-label={`${position} · ${action}`}
        onClick={() => selection.select(expanded ? null : identity)}
        className="flex min-h-[44px] min-w-0 grow basis-44 items-center gap-1 rounded focus-visible:outline-2 focus-visible:outline-offset-1"
      >
        {children}
        <Chevron size={16} aria-hidden="true" className="shrink-0 text-[var(--mut)]" />
      </button>
      {expanded && (
        <div
          tabIndex={0}
          data-testid={contentId}
          className="order-last max-h-[min(28dvh,12rem)] min-w-0 basis-full overflow-y-auto rounded bg-[var(--surface-conversation)] p-2 text-sm [overflow-wrap:anywhere] whitespace-pre-wrap text-[var(--tx)]"
        >
          {content}
        </div>
      )}
    </>
  );
}
