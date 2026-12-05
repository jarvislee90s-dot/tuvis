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
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { ChevronDown, ChevronRight, FoldVertical, UnfoldVertical } from "lucide-react";
import { useTranslation } from "react-i18next";
import { CopyButton } from "./CopyableTextBlock";
import type { ProjectedCommandExecution } from "./codexIpcApi";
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

/** 展示并逐字复制服务端已授权的命令与输出投影。 */
export function CommandExecutionCard({
  execution,
  messageId,
}: {
  execution: ProjectedCommandExecution;
  messageId: string;
}) {
  const { t } = useTranslation();
  return (
    <div
      data-testid={`codex-command-${messageId}`}
      className="mt-1 max-w-full rounded-lg border border-[var(--cb)] bg-[var(--cd)] px-3 py-2 text-sm text-[var(--tx)]"
    >
      {execution.command !== null && (
        <div>
          <CopyButton text={execution.command} label={t("mobile.msgRender.copy")} />
          <pre className="overflow-x-auto font-mono break-words whitespace-pre-wrap">
            {execution.command}
          </pre>
        </div>
      )}
      <div className="mt-1 flex flex-wrap gap-x-2 gap-y-1 text-[var(--mut)]">
        {execution.cwd !== null && <span>{execution.cwd}</span>}
        {execution.status !== null && <span>{execution.status}</span>}
        {execution.exitCode !== null && <span>exit {execution.exitCode}</span>}
      </div>
      {execution.output !== null && (
        <div>
          <CopyButton text={execution.output} label={t("mobile.msgRender.copy")} />
          <pre
            data-testid={`codex-command-output-${messageId}`}
            className="mt-2 max-h-60 overflow-auto font-mono break-words whitespace-pre-wrap"
          >
            {execution.output}
          </pre>
        </div>
      )}
    </div>
  );
}

export interface TurnActivityRevealTarget {
  /** 按消息 seq 定位（书签/锚点跳转）。 */
  seq?: number;
  /** 按投影消息 id 定位（文件面板「定位最近引用」）。 */
  messageId?: string;
}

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
  /** 定位目标（C09）：目标在折叠段内时先揭示所属段与条目，调用方再滚动。 */
  reveal?: TurnActivityRevealTarget | null;
  /** C11：工作区顶栏「过程」快捷键信号（自增触发；全开 → 全收，否则全开）。 */
  batchToggleSignal?: number;
  /** C11：向调用方报告批量开关状态（是否有执行段 / 是否全部收起）。 */
  onBatchStateChange?: (state: { available: boolean; allCollapsed: boolean }) => void;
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
  reveal = null,
  batchToggleSignal,
  onBatchStateChange,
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

  /** 定位目标所属的折叠段/条目（C09）：只有收进外层段的执行消息会因段收起而不在
   *  DOM 里；这里按 seq 或消息 id 找出稳定键，供下面的揭示 effect 使用。
   *  用两个字符串键而非 memo 对象作 effect 依赖（React Compiler 无法保留对象 memo；
   *  计算本身只是对段行的线性扫描）。
   *  C09 补充：逐工具折叠（未成段的执行消息，perToolFold）同样会隐藏正文——
   *  目标落在这种行里时揭示其内层条目（entry key = 该消息行键）。 */
  let revealSegmentKey: string | null = null;
  let revealEntryKey: string | null = null;
  let revealPerToolEntryKey: string | null = null;
  if (reveal !== null) {
    const bySeq = reveal.seq !== undefined;
    const byId = bySeq ? false : typeof reveal.messageId === "string";
    if (bySeq || byId) {
      const matches = (message: M) =>
        bySeq ? message.seq === reveal.seq : message.id === reveal.messageId;
      for (const row of segmentRows) {
        for (let entryIndex = 0; entryIndex < row.messages.length; entryIndex += 1) {
          const message = row.messages[entryIndex];
          if (!matches(message)) continue;
          revealSegmentKey = row.key;
          revealEntryKey =
            source?.kind === "codexDesktop" && message.id
              ? turnActivityItemEntryKey(row.sessionId, row.turnId, message.id)
              : turnActivityEntryKey(row.key, entryIndex);
          break;
        }
        if (revealSegmentKey !== null) break;
      }
      if (revealSegmentKey === null) {
        for (const row of projection.rows) {
          if (row.type !== "message" || !row.perToolFold) continue;
          if (!matches(row.message)) continue;
          revealPerToolEntryKey = row.key;
          break;
        }
      }
    }
  }

  // 定位前先揭示：打开所属段与内层条目（只增不减——用户已展开的保持展开）。
  useEffect(() => {
    if (revealPerToolEntryKey !== null) {
      setOpenState((prev) => {
        const base = prev.sessionId === sessionId ? prev : emptyOpenState(sessionId);
        if (base.entries.get(revealPerToolEntryKey as string) === true) return base;
        return {
          ...base,
          entries: new Map(base.entries).set(revealPerToolEntryKey as string, true),
        };
      });
      return;
    }
    if (revealSegmentKey === null || revealEntryKey === null) return;
    setOpenState((prev) => {
      const base = prev.sessionId === sessionId ? prev : emptyOpenState(sessionId);
      const segments = base.segments.has(revealSegmentKey as string)
        ? base.segments
        : new Set(base.segments).add(revealSegmentKey as string);
      const entries =
        base.entries.get(revealEntryKey as string) === true
          ? base.entries
          : new Map(base.entries).set(revealEntryKey as string, true);
      if (segments === base.segments && entries === base.entries) return base;
      return { ...base, segments, entries };
    });
  }, [revealSegmentKey, revealEntryKey, revealPerToolEntryKey, sessionId]);

  // C11：工作区顶栏「过程」快捷键的组内实现——信号自增触发一次批量开合。
  const lastBatchToggleRef = useRef(batchToggleSignal);
  useEffect(() => {
    if (batchToggleSignal === undefined) return;
    if (lastBatchToggleRef.current === batchToggleSignal) return;
    lastBatchToggleRef.current = batchToggleSignal;
    if (segmentRows.length === 0) return;
    setOpenState((prev) => {
      const base = prev.sessionId === sessionId ? prev : emptyOpenState(sessionId);
      const allCollapsed = segmentRows.every((row) => !base.segments.has(row.key));
      const segments = new Set(base.segments);
      if (allCollapsed) for (const row of segmentRows) segments.add(row.key);
      else segments.clear();
      return { ...base, segments };
    });
  }, [batchToggleSignal, segmentRows, sessionId]);

  // 向顶栏报告可用性/当前是否全部收起（无执行段 → 不可用）。
  useEffect(() => {
    if (onBatchStateChange === undefined) return;
    const available = segmentRows.length > 0;
    const allCollapsed = available && !segmentRows.some((row) => current.segments.has(row.key));
    onBatchStateChange({ available, allCollapsed });
  }, [onBatchStateChange, segmentRows, current.segments]);

  const allSegmentsCollapsed =
    segmentRows.length > 0 && segmentRows.every((row) => !current.segments.has(row.key));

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
      const allCollapsed =
        segmentRows.length > 0 && segmentRows.every((row) => !base.segments.has(row.key));
      if (!allCollapsed) return { ...base, segments: new Set() };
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
        data-message-id={message.id}
        // UI-4：过程折叠保留四圆角容器；边界与焦点由共享 .fold-toggle 提供，
        // 与普通详情/归档的逐工具折叠同一可点区样式（浅深两态一致）。
        className="fold-entry"
      >
        <button
          type="button"
          data-testid={toggleTestId}
          aria-expanded={open}
          onClick={() => toggleEntry(entryKey, message)}
          className="fold-toggle text-sm"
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
            aria-label={
              allSegmentsCollapsed
                ? t("mobile.turnActivity.expandAll")
                : t("mobile.turnActivity.collapseAll")
            }
            onClick={toggleAllSegments}
            className="fold-focus inline-flex items-center gap-1 rounded-full bg-[var(--cb)] px-3 py-1 text-xs text-[var(--tx)]"
          >
            {allSegmentsCollapsed ? <UnfoldVertical size={13} /> : <FoldVertical size={13} />}
            {allSegmentsCollapsed
              ? t("mobile.turnActivity.expandAll")
              : t("mobile.turnActivity.collapseAll")}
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
                data-message-id={row.message.id}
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
                className="fold-focus flex w-full items-center gap-1.5 rounded-xl border border-dashed border-[var(--cb)] bg-[var(--cbg)]/60 px-2 py-1.5 text-left text-sm text-[var(--mut)] hover:bg-[var(--cb)]/60 dark:hover:bg-[var(--btnp)]"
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
