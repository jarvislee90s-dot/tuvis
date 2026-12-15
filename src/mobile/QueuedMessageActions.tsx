// T11：共享的队列逐项动作（2026-11-25）
//
// 边界（spec §8.2 / D24）：
// - 只有尚未派发的条目（pending）出现插队、撤回、编辑；sent/failed/unknown 只呈现
//   状态，不提供任何动作（未知绝不重发，失败也不在此自动重试）；
// - 插队优先使用宿主已验证的原生 steer；原生不可用但已确认「打断当前回合 → 只发送
//   所选项」组合时，操作处明确说明会打断并要求确认；宿主能力未验证时入口禁用并说明，
//   不伪造支持；
// - 撤回只取消所点条目，其他条目保持原顺序（由父组件按稳定 id 落账）；
// - 编辑/取回把条目交回父组件的草稿；已有草稿时必须确认替换，绝不静默覆盖；
// - 组件没有定时器、没有队列状态机，也绝不自动派发下一条——派发权只在宿主/父组件。
import { useEffect, useState } from "react";
import i18n from "@/i18n";

/** 队列条目状态：只有 pending 可操作；其余为如实状态呈现。 */
export type QueuedMessageState = "pending" | "sent" | "failed" | "unknown";

/** 宿主已验证的插队路径（未验证 = unsupported，入口禁用并说明）。 */
export type QueueSteerPath = "native" | "interrupt" | "unsupported";

export interface QueuedMessageItem {
  /** 稳定条目身份（服务端/宿主 id；React key 与回调归属都只看它）。 */
  id: string;
  state: QueuedMessageState;
  /** 待发位次（pending 用；缺省按当前渲染顺序显示）。 */
  position?: number;
  /** 行内预览（调用方负责截断/剥签名）。 */
  preview: string;
  /** 完整正文（仅用于 title，便于悬停/读屏取全）。 */
  content?: string;
}

export interface QueuedMessageActionsProps {
  items: QueuedMessageItem[];
  /** 宿主已验证的插队路径。 */
  steer: QueueSteerPath;
  /** 当前是否有运行中的回合（插队只在运行中可用）。 */
  running: boolean;
  /** 输入框是否已有草稿（取回编辑时必须确认替换）。 */
  hasDraft: boolean;
  /** 任一队列动作在途：全部逐项动作与确认按钮禁用，防重复提交。 */
  busy?: boolean;
  /** 面板标题（缺省走 i18n）。 */
  title?: string;
  onSteer?: (item: QueuedMessageItem) => void;
  onRetract?: (item: QueuedMessageItem) => void;
  onRecall?: (item: QueuedMessageItem) => void;
  className?: string;
}

const STATE_LABEL_KEY: Record<QueuedMessageState, string> = {
  pending: "mobile.composer.queue.statePending",
  sent: "mobile.composer.queue.stateSent",
  failed: "mobile.composer.queue.stateFailed",
  unknown: "mobile.composer.queue.stateUnknown",
};

const STATE_CLASS: Record<QueuedMessageState, string> = {
  pending: "",
  sent: "status-good",
  failed: "status-danger",
  unknown: "status-warn",
};

type PendingConfirm = { itemId: string; action: "steer" | "recall" } | null;

function steerHint(path: QueueSteerPath, running: boolean): string {
  if (path === "unsupported") return i18n.t("mobile.composer.queue.steerUnsupportedHint");
  if (!running) return i18n.t("mobile.composer.queue.steerNotRunningHint");
  return path === "native"
    ? i18n.t("mobile.composer.queue.steerNativeHint")
    : i18n.t("mobile.composer.queue.steerInterruptHint");
}

/** 队列逐项动作面板：结构、文案、确认与禁用态单点维护，状态仍由父组件持有。 */
export default function QueuedMessageActions({
  items,
  steer,
  running,
  hasDraft,
  busy = false,
  title,
  onSteer,
  onRetract,
  onRecall,
  className,
}: QueuedMessageActionsProps) {
  const [pendingConfirm, setPendingConfirm] = useState<PendingConfirm>(null);

  // 条目被移除或已不再是 pending（派发/撤回/他端处理）→ 收起悬空的确认，
  // 但绝不自动执行任何动作。
  useEffect(() => {
    if (pendingConfirm === null) return;
    const item = items.find((candidate) => candidate.id === pendingConfirm.itemId);
    if (item === undefined || item.state !== "pending") setPendingConfirm(null);
  }, [items, pendingConfirm]);

  if (items.length === 0) return null;

  const pendingCount = items.filter((item) => item.state === "pending").length;
  const actionsDisabled = busy;
  const steerDisabled = busy || steer === "unsupported" || !running;
  const panelTitle = title ?? i18n.t("mobile.composer.queue.title");

  const confirmFor = (itemId: string): PendingConfirm =>
    pendingConfirm?.itemId === itemId ? pendingConfirm : null;

  const handleSteer = (item: QueuedMessageItem) => {
    if (steerDisabled) return;
    if (steer === "interrupt") {
      setPendingConfirm({ itemId: item.id, action: "steer" });
      return;
    }
    onSteer?.(item);
  };

  const handleEdit = (item: QueuedMessageItem) => {
    if (actionsDisabled) return;
    if (hasDraft) {
      setPendingConfirm({ itemId: item.id, action: "recall" });
      return;
    }
    onRecall?.(item);
  };

  const resolveConfirm = (item: QueuedMessageItem, action: "steer" | "recall") => {
    if (actionsDisabled) return;
    setPendingConfirm(null);
    if (action === "steer") onSteer?.(item);
    else onRecall?.(item);
  };

  return (
    <section
      className={`queue-sheet ${className ?? ""}`}
      aria-label={panelTitle}
      data-testid="queue-sheet"
    >
      <div className="queue-heading">
        <strong>{panelTitle}</strong>
        <span data-testid="queue-count" className="queue-count">
          {i18n.t("mobile.composer.queue.count", { n: pendingCount })}
        </span>
      </div>
      <ol>
        {items.map((item, index) => {
          const pending = item.state === "pending";
          const confirm = confirmFor(item.id);
          const position = item.position ?? index + 1;
          return (
            <li
              key={item.id}
              data-testid={`queue-item-${item.id}`}
              data-item-id={item.id}
              data-state={item.state}
            >
              <div className="queue-row composer-queue-row">
                <span className="queue-index" aria-hidden="true">
                  {position}
                </span>
                <span
                  className="queue-message"
                  title={item.content ?? item.preview}
                  data-testid={`queue-message-${item.id}`}
                >
                  {item.preview}
                </span>
                {pending ? (
                  <div className="queue-actions">
                    <button
                      type="button"
                      data-testid={`queue-steer-${item.id}`}
                      aria-label={i18n.t("mobile.composer.queue.steerAria", {
                        preview: item.preview,
                      })}
                      disabled={steerDisabled}
                      onClick={() => handleSteer(item)}
                      className="ui-button queue-action"
                    >
                      {i18n.t("mobile.composer.queue.steer")}
                    </button>
                    <button
                      type="button"
                      data-testid={`queue-edit-${item.id}`}
                      aria-label={i18n.t("mobile.composer.queue.editAria", {
                        preview: item.preview,
                      })}
                      disabled={actionsDisabled}
                      onClick={() => handleEdit(item)}
                      className="ui-button queue-action"
                    >
                      {i18n.t("mobile.composer.queue.edit")}
                    </button>
                    <button
                      type="button"
                      data-testid={`queue-retract-${item.id}`}
                      aria-label={i18n.t("mobile.composer.queue.retractAria", {
                        preview: item.preview,
                      })}
                      disabled={actionsDisabled}
                      onClick={() => onRetract?.(item)}
                      className="ui-button queue-action"
                    >
                      {i18n.t("mobile.composer.queue.retract")}
                    </button>
                  </div>
                ) : (
                  <span
                    data-testid={`queue-state-${item.id}`}
                    data-state={item.state}
                    className={`queue-state ${STATE_CLASS[item.state]}`}
                  >
                    {i18n.t(STATE_LABEL_KEY[item.state])}
                  </span>
                )}
              </div>
              {pending && (
                <span className="queue-hint" data-testid={`queue-hint-${item.id}`}>
                  {steerHint(steer, running)}
                </span>
              )}
              {pending && confirm !== null && (
                <div
                  className="queue-confirm"
                  role="group"
                  data-testid={`queue-confirm-${item.id}`}
                  data-confirm-action={confirm.action}
                  aria-label={i18n.t("mobile.composer.queue.confirmAria")}
                >
                  <span>
                    {confirm.action === "steer"
                      ? i18n.t("mobile.composer.queue.steerConfirmText")
                      : i18n.t("mobile.composer.queue.editConfirmText")}
                  </span>
                  <button
                    type="button"
                    data-testid={`queue-confirm-yes-${item.id}`}
                    data-confirm-action={confirm.action}
                    disabled={actionsDisabled}
                    onClick={() => resolveConfirm(item, confirm.action)}
                    className="ui-button ui-button--danger"
                  >
                    {confirm.action === "steer"
                      ? i18n.t("mobile.composer.queue.steerConfirmAction")
                      : i18n.t("mobile.composer.queue.editConfirmAction")}
                  </button>
                  <button
                    type="button"
                    data-testid={`queue-cancel-${item.id}`}
                    disabled={actionsDisabled}
                    onClick={() => setPendingConfirm(null)}
                    className="ui-button"
                  >
                    {i18n.t("mobile.composer.queue.cancel")}
                  </button>
                </div>
              )}
            </li>
          );
        })}
      </ol>
    </section>
  );
}
