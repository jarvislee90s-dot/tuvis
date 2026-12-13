// Tuvis 本地待发队列（Q6）：只展示本设备可见项，所有写动作由父面板编排。
// 默认展开；每行是「第 N 条 | 20 字素摘要 | 插队 / 编辑 / 撤回」。
import i18n from "@/i18n";
import type { LocalQueueView } from "@/lib/api/zcodeControl";
import { zcodeQueuePreview } from "./zcode-local-queue-state";

export interface ZcodeLocalQueuePanelProps {
  view: LocalQueueView | null;
  busy: boolean;
  /** 仍有未人工核对的投递/停止结果：继续队列与插队都必须先核对（Task A）。 */
  reviewRequired?: boolean;
  /**
   * 宿主已验证的插队路径（T13-Z / D24）：
   * - `interrupt` = 已验证「先终止当前回合，再只发送所选项」的降级路径；
   * - `send` = 当前空闲，插队等价于只把所选项提前发送；
   * - `unsupported` = 能力未开闸或目标歧义：入口禁用并给出原因，绝不试发/错停。
   * ZCode 没有原生 steer 证据，因此不会出现 `native`。
   *
   * **缺省为 `unsupported`**：忘记传 = 安全禁用，绝不默认宣称宿主已验证插队路径。
   */
  jump?: ZcodeLocalQueueJumpPath;
  /** `jump === "unsupported"` 时的可见原因（父面板按宿主矩阵/暂停屏障计算）。 */
  jumpBlockedReason?: string | null;
  onPrioritize: (itemId: string, expectedVersion: number) => void;
  onEdit: (itemId: string, expectedVersion: number) => void;
  onRetract: (itemId: string, expectedVersion: number) => void;
  onResume: () => void;
  onRecoverEdit?: (requestId: string) => void;
}

/** ZCode 本地待发可用的插队路径（与共享队列词汇的 steer 三态同构）。 */
export type ZcodeLocalQueueJumpPath = "interrupt" | "send" | "unsupported";

export default function ZcodeLocalQueuePanel({
  view,
  busy,
  reviewRequired = false,
  jump = "unsupported",
  jumpBlockedReason = null,
  onPrioritize,
  onEdit,
  onRetract,
  onResume,
  onRecoverEdit,
}: ZcodeLocalQueuePanelProps) {
  if (view === null) return null;
  const visible = view.items.filter(
    (item) => item.state !== "cancelled" && item.state !== "accepted"
  );
  // 2026-11-04 用户裁决：面板只在「队列里还有可见消息（或可恢复的编辑）」时挂出。
  // 纯暂停（0 条）不再常驻——打断/插队后的暂停语义不变（新排队消息仍需手动
  // 「继续队列」），只是空队列时不再整块挂出占位。
  if (visible.length === 0 && view.recoverableEdits.length === 0) return null;

  return (
    <section
      data-testid="zcode-local-queue"
      data-version={view.version}
      data-auto-drain={view.autoDrain ? "true" : "false"}
      data-jump-path={jump}
      className="mb-2 rounded-lg border border-[var(--cb)] bg-[var(--cbg)] px-2 py-1.5"
    >
      <div className="flex flex-wrap items-center gap-2">
        <span className="text-xs font-medium text-[var(--tx)]">
          {i18n.t("mobile.zcodeControl.localQueueTitle")}
        </span>
        <span className="text-[11px] text-[var(--mut)]">{visible.length}</span>
        {!view.autoDrain && (
          <button
            type="button"
            data-testid="zcode-local-queue-resume"
            disabled={busy || reviewRequired}
            title={
              reviewRequired ? i18n.t("mobile.zcodeControl.localQueueReviewRequired") : undefined
            }
            onClick={onResume}
            className="ml-auto rounded-full border border-[var(--cb)] px-2 py-0.5 text-[11px] text-[var(--tx)] disabled:opacity-40"
          >
            {i18n.t("mobile.zcodeControl.localQueueResume")}
          </button>
        )}
      </div>
      {reviewRequired && (
        <p
          data-testid="zcode-local-queue-review-required"
          data-reason-code="queue_review_required"
          className="mt-1 text-[11px] text-[var(--mut)]"
        >
          {i18n.t("mobile.zcodeControl.localQueueReviewRequired")}
        </p>
      )}
      {!view.autoDrain && (
        <p data-testid="zcode-local-queue-paused" className="mt-1 text-[11px] text-[var(--mut)]">
          {i18n.t("mobile.zcodeControl.localQueuePaused")}
        </p>
      )}
      {jump === "unsupported" && visible.some((item) => item.state === "queued") && (
        // 已确认宿主动作不支持/目标歧义时，入口禁用并把原因说在列表上方一次；
        // 绝不把「点了才知道不行」留给用户，也绝不猜停其他回合。
        <p
          data-testid="zcode-local-queue-jump-blocked"
          data-jump-path="unsupported"
          className="mt-1 text-[11px] text-[var(--mut)]"
        >
          {jumpBlockedReason ?? i18n.t("mobile.composer.queue.steerUnsupportedHint")}
        </p>
      )}
      {visible.length > 0 && (
        <ul className="mt-1 divide-y divide-[var(--cb)]">
          {visible.map((item) => {
            const writable = !busy && item.state === "queued";
            // 插队会改变派发顺序：未核对 barrier 存在时必须先在“待核对结果”里核对。
            // 宿主能力未开闸/目标歧义（jump="unsupported"）时入口禁用并给出原因。
            const canPrioritize = writable && !reviewRequired && jump !== "unsupported";
            const prioritizeReason = reviewRequired
              ? i18n.t("mobile.zcodeControl.localQueueReviewRequired")
              : jump === "unsupported"
                ? (jumpBlockedReason ?? i18n.t("mobile.composer.queue.steerUnsupportedHint"))
                : undefined;
            return (
              <li
                key={item.itemId}
                data-testid="zcode-local-item"
                data-item-id={item.itemId}
                data-item-version={item.itemVersion}
                className="composer-queue-row flex flex-wrap items-center gap-x-2 gap-y-1 py-1"
              >
                <span className="shrink-0 text-[11px] text-[var(--mut)]">
                  {i18n.t("mobile.zcodeControl.localQueuePosition", { position: item.position })}
                </span>
                <span
                  className="min-w-0 flex-1 truncate text-xs text-[var(--tx)]"
                  title={item.textPreview}
                >
                  {zcodeQueuePreview(item.textPreview)}
                </span>
                {item.state !== "queued" && (
                  <span
                    data-testid="zcode-local-item-state"
                    data-state={item.state}
                    className="shrink-0 text-[10px] text-[var(--mut)]"
                  >
                    {i18n.t(
                      item.state === "unknown"
                        ? "mobile.zcodeControl.localQueueStateUnknown"
                        : item.state === "dispatching"
                          ? "mobile.zcodeControl.localQueueStateDispatching"
                          : "mobile.zcodeControl.localQueueStateFailed"
                    )}
                  </span>
                )}
                {item.hasAttachments && (
                  <span
                    data-testid="zcode-local-item-attachments"
                    title={i18n.t("mobile.zcodeControl.localQueueHasAttachments")}
                    className="shrink-0 text-[11px] text-[var(--mut)]"
                  >
                    📎
                  </span>
                )}
                <button
                  type="button"
                  disabled={!canPrioritize}
                  title={prioritizeReason}
                  onClick={() => onPrioritize(item.itemId, item.itemVersion)}
                  className="shrink-0 rounded-full border border-[var(--cb)] px-2 py-0.5 text-[11px] text-[var(--tx)] disabled:opacity-40"
                >
                  {i18n.t("mobile.composer.queue.steer")}
                </button>
                <button
                  type="button"
                  disabled={!writable}
                  onClick={() => onEdit(item.itemId, item.itemVersion)}
                  className="shrink-0 rounded-full border border-[var(--cb)] px-2 py-0.5 text-[11px] text-[var(--tx)] disabled:opacity-40"
                >
                  {i18n.t("mobile.composer.queue.edit")}
                </button>
                <button
                  type="button"
                  disabled={!writable}
                  onClick={() => onRetract(item.itemId, item.itemVersion)}
                  className="shrink-0 rounded-full border border-[var(--cb)] px-2 py-0.5 text-[11px] text-[var(--tx)] disabled:opacity-40"
                >
                  {i18n.t("mobile.composer.queue.retract")}
                </button>
              </li>
            );
          })}
        </ul>
      )}
      {view.recoverableEdits.length > 0 && (
        <div className="mt-1 flex flex-wrap gap-2">
          {view.recoverableEdits.map((edit) => (
            <button
              key={edit.requestId}
              type="button"
              disabled={busy || onRecoverEdit === undefined}
              onClick={() => onRecoverEdit?.(edit.requestId)}
              className="rounded-full border border-[var(--cb)] px-2 py-0.5 text-[11px] text-[var(--tx)] disabled:opacity-40"
            >
              {i18n.t("mobile.zcodeControl.localQueueRecoverEdit")}
            </button>
          ))}
        </div>
      )}
    </section>
  );
}
