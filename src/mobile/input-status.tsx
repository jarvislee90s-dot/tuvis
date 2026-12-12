// UI-3（设计 §9.1「输入框上方的信息如何伸缩」）：输入区共享状态区的唯一实现。
//
// 详情页与两套 composer 不再各写一套状态行：把「可能已写未知 / 当前阻断 / 回执 /
// 一般提示 / 诊断」汇成结构化条目，交给本组件统一排序、去重与收拢：
// - 可能已写未知与当前阻断优先，其余条目有界显示，多余项收进「另有 N 项」；
// - 无内容不占行（空数组直接不渲染）；
// - 长文换行，展开面板限高可滚动（软键盘/短横屏仍可达输入框与主位）；
// - 诊断类条目只在用户按需展开后出现；
// - 审批/问答的可操作表单不在这里复制——本区只呈现事实与去处。
import { type ReactNode, useMemo, useState } from "react";
import i18n from "@/i18n";

export type InputStatusTone = "unknown" | "blocked" | "receipt" | "info" | "diagnostic";

export interface InputStatusEntry {
  /** 去重键：原目标 + 动作/请求。同一事实多来源上报时只呈现一次。 */
  dedupeKey: string;
  tone: InputStatusTone;
  content: ReactNode;
  /** 文本等价物：仅用于跨来源去重（content 是节点时也能按同一句话折叠）。 */
  dedupeText?: string;
  /** 诊断/细节：只在展开后显示。 */
  detail?: ReactNode;
}

const TONE_RANK: Record<InputStatusTone, number> = {
  unknown: 0,
  blocked: 1,
  receipt: 2,
  info: 3,
  diagnostic: 4,
};

/** 常驻可见上限：未知/阻断优先占位，其余条目在此上限内补足。 */
const VISIBLE_LIMIT = 2;

/** 排序 + 去重（纯函数，便于单测）。同键保留首个上报者（不合并内容）。 */
export function mergeInputStatusEntries(
  entries: readonly (InputStatusEntry | null | undefined)[]
): InputStatusEntry[] {
  const seen = new Set<string>();
  const merged: InputStatusEntry[] = [];
  for (const entry of entries) {
    if (entry === null || entry === undefined) continue;
    const key = `${entry.tone}:${entry.dedupeText ?? entry.dedupeKey}`;
    if (seen.has(key)) continue;
    seen.add(key);
    merged.push(entry);
  }
  return merged.sort((a, b) => TONE_RANK[a.tone] - TONE_RANK[b.tone]);
}

export default function InputStatusArea({
  entries,
  testId = "input-status",
}: {
  entries: readonly (InputStatusEntry | null | undefined)[];
  testId?: string;
}) {
  const [expanded, setExpanded] = useState(false);
  const merged = useMemo(() => mergeInputStatusEntries(entries), [entries]);
  if (merged.length === 0) return null;

  const primary = merged.filter((entry) => entry.tone !== "diagnostic");
  const visible = primary.slice(0, VISIBLE_LIMIT);
  const hidden = merged.filter((entry) => !visible.includes(entry));
  /** 常驻条目的诊断细节也按需显示，计入「另有 N 项」。 */
  const extraDetails = visible.filter((entry) => entry.detail !== undefined);
  const hiddenCount = hidden.length + extraDetails.length;

  return (
    <div
      data-testid={testId}
      data-count={merged.length}
      role="status"
      aria-live="polite"
      className="mb-2 space-y-1 text-xs"
    >
      {visible.map((entry) => (
        <div
          key={`${entry.tone}:${entry.dedupeKey}`}
          data-tone={entry.tone}
          data-status-key={entry.dedupeKey}
          className="[overflow-wrap:anywhere] whitespace-pre-wrap"
        >
          {entry.content}
        </div>
      ))}
      {hiddenCount > 0 && !expanded && (
        <button
          type="button"
          data-testid={`${testId}-more`}
          onClick={() => setExpanded(true)}
          className="text-[11px] text-[var(--mut)] underline"
        >
          {i18n.t("mobile.inputStatus.more", { count: hiddenCount })}
        </button>
      )}
      {expanded && hiddenCount > 0 && (
        <div
          data-testid={`${testId}-detail`}
          className="max-h-40 space-y-1 overflow-y-auto overscroll-contain rounded-lg border border-[var(--cb)] bg-[var(--cd)] px-2 py-1.5"
        >
          {hidden.map((entry) => (
            <div
              key={`${entry.tone}:${entry.dedupeKey}`}
              data-tone={entry.tone}
              data-status-key={entry.dedupeKey}
              className="[overflow-wrap:anywhere] whitespace-pre-wrap"
            >
              {entry.content}
              {entry.detail !== undefined && (
                <div
                  data-testid={`${testId}-diagnostic`}
                  className="mt-0.5 text-[11px] text-[var(--mut)]"
                >
                  {entry.detail}
                </div>
              )}
            </div>
          ))}
          {extraDetails.map((entry) => (
            <div
              key={`detail:${entry.dedupeKey}`}
              data-testid={`${testId}-diagnostic`}
              data-status-key={entry.dedupeKey}
              className="text-[11px] [overflow-wrap:anywhere] whitespace-pre-wrap text-[var(--mut)]"
            >
              {entry.detail}
            </div>
          ))}
          <button
            type="button"
            data-testid={`${testId}-collapse`}
            onClick={() => setExpanded(false)}
            className="text-[11px] text-[var(--mut)] underline"
          >
            {i18n.t("mobile.inputStatus.collapse")}
          </button>
        </div>
      )}
    </div>
  );
}
