// T16：外层工作段与内层工具详情（共享组件，2026-11-26）
//
// 边界（spec §4 + T15 取证结论）：
// - 只消费来源已提供的既有消息字段与调用方显式给出的可靠时长；不新增协议、
//   不读颜色、不用时间/长度猜回合。
// - 已知执行类消息只有在显式来源合格、连续整段共享同一 turnId、回合起点和全部
//   关键内容归属都明确时才收进外层；用户、插话、正文、pending、未知类别一律可见。
// - UI-A：Codex commandExecution 必须有结构化 item；pending 以 turnId+itemId 落在
//   对应项之后并成为分段边界。缺 id、partial/stale、未知 item/无归属卡均逐工具降级。
// - `useCodexThread().turnActivity` 是生产接入口；本组件不再只供 Gallery。真实宿主
//   不存在时只证明投影/组件契约，不宣称真机验收。
import { useMemo, useState, type ReactNode } from "react";
import { ChevronDown, ChevronRight } from "lucide-react";
import { useTranslation } from "react-i18next";
import {
  collapsedLabel,
  projectTurnActivity,
  turnActivityEntryKey,
  turnActivityItemEntryKey,
  type TurnActivityBlockedStatus,
  type TurnActivityDurationSource,
  type TurnActivityMessage,
  type TurnActivityPending,
  type TurnActivitySource,
  type TurnActivitySegmentRow,
  type TurnActivityStatus,
} from "./message-fold";

export interface TurnActivityGroupProps<
  M extends TurnActivityMessage,
  P extends TurnActivityPending = TurnActivityPending,
> {
  /** 稳定会话身份（展开状态键的一部分；换会话必须换值）。 */
  sessionId: string;
  messages: readonly M[];
  /** 生产来源资格；未传/非 ready/stale 时逐工具降级。 */
  source?: TurnActivitySource;
  /** 当前操作卡；按 turnId+itemId 插入对应执行项之后。 */
  pending?: readonly P[];
  /** 正文渲染器：沿用调用方现有逐 kind 渲染（Markdown / 计划卡 / 工具参数）。 */
  renderBody: (message: M) => ReactNode;
  /** 操作卡渲染器；缺省只显示 requestKey，调用方生产接入应提供既有交互卡。 */
  renderPending?: (pending: P) => ReactNode;
  /** 调用方显式提供的可靠时长；缺失/非法 → 摘要省略时长（绝不用当前时间补）。 */
  durationByTurn?: TurnActivityDurationSource;
  className?: string;
  testId?: string;
}

interface OpenState {
  sessionId: string;
  /** 外层执行段手动态：key = 稳定段键。缺省 = 收起。 */
  segments: ReadonlySet<string>;
  /** 内层工具详情覆盖：key = 段键/回退消息键 + 条目序号；缺省走 wire collapsed。 */
  entries: ReadonlyMap<string, boolean>;
}

function emptyOpenState(sessionId: string): OpenState {
  return { sessionId, segments: new Set(), entries: new Map() };
}

function messageDomId(message: TurnActivityMessage): string {
  return message.id ?? String(message.seq ?? "unknown");
}

function segmentPrefixKey(status: TurnActivityStatus | null): string {
  if (status === "completed") return "mobile.turnActivity.worked";
  if (status === "inProgress") return "mobile.turnActivity.running";
  return "mobile.turnActivity.activity";
}

export default function TurnActivityGroup<
  M extends TurnActivityMessage,
  P extends TurnActivityPending = TurnActivityPending,
>({
  sessionId,
  messages,
  source,
  pending = [],
  renderBody,
  renderPending,
  durationByTurn,
  className = "",
  testId = "turn-activity",
}: TurnActivityGroupProps<M, P>) {
  const { t } = useTranslation();
  const [openState, setOpenState] = useState<OpenState>(() => emptyOpenState(sessionId));
  // 换会话即视为无手动态（不沿用上一会话的展开键）；不额外 setState，避免闪烁。
  const current = openState.sessionId === sessionId ? openState : emptyOpenState(sessionId);

  const projection = useMemo(
    () => projectTurnActivity(sessionId, messages, { source, pending, durationByTurn }),
    [sessionId, messages, source, pending, durationByTurn]
  );
  const segmentRows = useMemo(
    () => projection.rows.filter((row): row is TurnActivitySegmentRow<M> => row.type === "segment"),
    [projection]
  );

  const allSegmentsOpen =
    segmentRows.length > 0 && segmentRows.every((row) => current.segments.has(row.key));

  const defaultEntryOpen = (message: M): boolean => message.collapsed === false;

  const isEntryOpen = (entryKey: string, message: M): boolean =>
    current.entries.get(entryKey) ?? defaultEntryOpen(message);

  const toggleSegment = (segmentKey: string) => {
    setOpenState((prev) => {
      const base = prev.sessionId === sessionId ? prev : emptyOpenState(sessionId);
      const segments = new Set(base.segments);
      if (segments.has(segmentKey)) segments.delete(segmentKey);
      else segments.add(segmentKey);
      return { ...base, segments };
    });
  };

  const toggleEntry = (entryKey: string, message: M) => {
    setOpenState((prev) => {
      const base = prev.sessionId === sessionId ? prev : emptyOpenState(sessionId);
      const entries = new Map(base.entries);
      entries.set(entryKey, !(base.entries.get(entryKey) ?? defaultEntryOpen(message)));
      return { ...base, entries };
    });
  };

  /** 批量开关只操作外层执行段；内层 entries 覆盖表一字不动。 */
  const toggleAllSegments = () => {
    setOpenState((prev) => {
      const base = prev.sessionId === sessionId ? prev : emptyOpenState(sessionId);
      const allOpen =
        segmentRows.length > 0 && segmentRows.every((row) => base.segments.has(row.key));
      if (allOpen) return { ...base, segments: new Set() };
      const segments = new Set(base.segments);
      for (const row of segmentRows) segments.add(row.key);
      return { ...base, segments };
    });
  };

  const formatDuration = (durationMs: number): string => {
    const totalSeconds = Math.max(0, Math.round(durationMs / 1000));
    if (totalSeconds < 60) {
      return t("mobile.turnActivity.durationSeconds", { seconds: totalSeconds });
    }
    const minutes = Math.floor(totalSeconds / 60);
    const seconds = totalSeconds % 60;
    return t("mobile.turnActivity.durationMinutes", { minutes, seconds });
  };

  const blockedStatusText = (status: TurnActivityBlockedStatus): string => {
    switch (status) {
      case "failed":
        return t("mobile.turnActivity.statusFailed");
      case "interrupted":
        return t("mobile.turnActivity.statusInterrupted");
      case "cancelled":
        return t("mobile.turnActivity.statusCancelled");
    }
  };

  const segmentSummary = (row: TurnActivitySegmentRow<M>): string => {
    const parts: string[] = [t(segmentPrefixKey(row.status))];
    if (row.counts.toolCalls > 0) {
      parts.push(t("mobile.turnActivity.toolCalls", { count: row.counts.toolCalls }));
    }
    if (row.counts.toolResults > 0) {
      parts.push(t("mobile.turnActivity.toolResults", { count: row.counts.toolResults }));
    }
    if (row.counts.thinking > 0) {
      parts.push(t("mobile.turnActivity.thinking", { count: row.counts.thinking }));
    }
    return parts.join(" · ");
  };

  const renderFoldedMessage = (
    message: M,
    entryKey: string,
    containerTestId: string,
    toggleTestId: string
  ) => {
    const open = isEntryOpen(entryKey, message);
    return (
      <div
        key={entryKey}
        data-testid={containerTestId}
        data-kind={message.kind}
        data-seq={message.seq}
      >
        <button
          type="button"
          data-testid={toggleTestId}
          aria-expanded={open}
          onClick={() => toggleEntry(entryKey, message)}
          className="-mx-1 flex w-[calc(100%+8px)] items-center gap-1 rounded-lg px-1 py-0.5 text-left text-xs text-[var(--mut)] hover:bg-[var(--cb)]/60 dark:hover:bg-[var(--btnp)]"
        >
          {open ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
          <span className="truncate">{collapsedLabel(message)}</span>
        </button>
        {open && <div className="mt-1">{renderBody(message)}</div>}
      </div>
    );
  };

  return (
    <div data-testid={testId} className={className}>
      {segmentRows.length > 0 && (
        <div className="mb-2 flex justify-end">
          <button
            type="button"
            data-testid="turn-activity-batch"
            onClick={toggleAllSegments}
            className="rounded-full bg-[var(--cb)] px-3 py-1 text-xs text-[var(--tx)]"
          >
            {allSegmentsOpen
              ? t("mobile.turnActivity.collapseAll")
              : t("mobile.turnActivity.expandAll")}
          </button>
        </div>
      )}
      <div role="list" className="space-y-2">
        {projection.rows.map((row) => {
          if (row.type === "status") {
            return (
              <p
                key={row.key}
                role="listitem"
                data-testid={`turn-activity-status-${row.turnId}`}
                data-status={row.status}
                className="rounded-lg border border-rose-500/30 bg-rose-500/10 px-3 py-1.5 text-xs text-rose-700 dark:text-rose-300"
              >
                {blockedStatusText(row.status)}
              </p>
            );
          }

          if (row.type === "pending") {
            return (
              <div
                key={row.key}
                role="listitem"
                data-testid={`turn-activity-pending-${row.pending.requestKey}`}
                data-turn-id={row.turnId ?? undefined}
              >
                {renderPending ? renderPending(row.pending) : row.pending.requestKey}
              </div>
            );
          }

          if (row.type === "message") {
            if (row.perToolFold) {
              return (
                <div key={row.key} role="listitem">
                  {renderFoldedMessage(
                    row.message,
                    row.key,
                    `turn-activity-message-${messageDomId(row.message)}`,
                    `turn-activity-message-toggle-${messageDomId(row.message)}`
                  )}
                </div>
              );
            }
            return (
              <div
                key={row.key}
                role="listitem"
                data-testid={`turn-activity-message-${messageDomId(row.message)}`}
                data-kind={row.message.kind}
                data-seq={row.message.seq}
              >
                {renderBody(row.message)}
              </div>
            );
          }

          const open = current.segments.has(row.key);
          return (
            <div
              key={row.key}
              role="listitem"
              data-testid={`turn-activity-segment-${row.turnId}-${row.segmentIndex}`}
              data-segment-key={row.key}
              data-turn-id={row.turnId}
              data-segment-index={row.segmentIndex}
            >
              <button
                type="button"
                data-testid={`turn-activity-segment-toggle-${row.turnId}-${row.segmentIndex}`}
                aria-expanded={open}
                onClick={() => toggleSegment(row.key)}
                className="flex w-full items-center gap-1.5 rounded-xl border border-dashed border-[var(--cb)] bg-[var(--cbg)]/60 px-2 py-1.5 text-left text-xs text-[var(--mut)] hover:bg-[var(--cb)]/60 dark:hover:bg-[var(--btnp)]"
              >
                {open ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
                <span className="min-w-0 flex-1 truncate">{segmentSummary(row)}</span>
                {row.status === "completed" &&
                  row.durationMs !== null &&
                  row.isLastSegmentOfTurn && (
                    <span
                      data-testid={`turn-activity-duration-${row.turnId}-${row.segmentIndex}`}
                      className="shrink-0"
                    >
                      {formatDuration(row.durationMs)}
                    </span>
                  )}
              </button>
              {open && (
                <div
                  data-testid={`turn-activity-segment-body-${row.turnId}-${row.segmentIndex}`}
                  className="mt-1 space-y-1 pl-2"
                >
                  {row.messages.map((message, entryIndex) => {
                    const entryKey =
                      source?.kind === "codexDesktop" && message.id
                        ? turnActivityItemEntryKey(row.sessionId, row.turnId, message.id)
                        : turnActivityEntryKey(row.key, entryIndex);
                    const containerTestId = `turn-activity-entry-${row.turnId}-${row.segmentIndex}-${entryIndex}`;
                    const toggleTestId = `turn-activity-entry-toggle-${row.turnId}-${row.segmentIndex}-${entryIndex}`;
                    return renderFoldedMessage(message, entryKey, containerTestId, toggleTestId);
                  })}
                </div>
              )}
            </div>
          );
        })}
      </div>
    </div>
  );
}
