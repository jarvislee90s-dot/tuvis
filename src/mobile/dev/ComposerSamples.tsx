// 开发样板：T11 共享发送／终止主位与队列逐项动作（2026-11-26）
//
// 用途：T17 接入本地开发组件样板入口，供浅深、320/360/720 与粗指针检查。
// 边界：只消费生产组件与生产 mobile.css；全部数据为静态样例，回调只更新本样板
// 日志；不接 API、不读写 localStorage、不设置 data-skin，也不被生产入口
// src/mobile/main.tsx / App.tsx 引用。真实 D24/steer 能力未核验时，这里只展示
// 共享组件形态与来源降级文案，不宣称任何来源已支持原生 steer。
import { useState } from "react";
import { useTranslation } from "react-i18next";
import ComposerPrimaryAction, { derivePrimaryAction } from "../ComposerPrimaryAction";
import QueuedMessageActions, { type QueuedMessageItem } from "../QueuedMessageActions";

const PRIMARY_STATES = [
  {
    id: "idle-empty",
    labelKey: "mobile.devSample.composerStateIdleEmpty",
    running: false,
    hasDraft: false,
    canSend: true,
    canStop: false,
  },
  {
    id: "idle-draft",
    labelKey: "mobile.devSample.composerStateIdleDraft",
    running: false,
    hasDraft: true,
    canSend: true,
    canStop: false,
  },
  {
    id: "running-empty",
    labelKey: "mobile.devSample.composerStateRunningEmpty",
    running: true,
    hasDraft: false,
    canSend: true,
    canStop: true,
  },
  {
    id: "running-draft",
    labelKey: "mobile.devSample.composerStateRunningDraft",
    running: true,
    hasDraft: true,
    canSend: true,
    canStop: true,
  },
] as const;

const QUEUE_ITEMS: QueuedMessageItem[] = [
  {
    id: "pending-a",
    state: "pending",
    position: 1,
    preview: "确认 320px 下的换行",
    content: "确认 320px 下的换行",
  },
  { id: "sent-c", state: "sent", preview: "已送达条目" },
  { id: "failed-d", state: "failed", preview: "失败条目" },
  { id: "unknown-e", state: "unknown", preview: "结果未知条目" },
];

export default function ComposerSamples() {
  const { t } = useTranslation();
  const [lastAction, setLastAction] = useState<string | null>(null);
  const log = (action: string) => setLastAction(action);

  return (
    <div className="space-y-5 bg-[var(--surface-canvas)] p-4 text-[var(--tx)]">
      <header className="space-y-1">
        <h1 className="text-base font-semibold">{t("mobile.devSample.composerPrimaryTitle")}</h1>
        <p className="text-xs text-[var(--mut)]">{t("mobile.devSample.composerPrimaryHint")}</p>
      </header>

      <section data-testid="composer-primary-samples" className="space-y-2">
        <h2 className="text-sm font-semibold">{t("mobile.devSample.composerPrimaryTitle")}</h2>
        <div className="grid gap-2 sm:grid-cols-2">
          {PRIMARY_STATES.map((state) => {
            const action = derivePrimaryAction({
              running: state.running,
              hasDraft: state.hasDraft,
              canSend: state.canSend,
              canStop: state.canStop,
            });
            return (
              <article
                key={state.id}
                data-testid={`composer-primary-case-${state.id}`}
                className="rounded-xl border border-[var(--stroke)] bg-[var(--surface-conversation)] p-3"
              >
                <p className="text-xs text-[var(--mut)]">{t(state.labelKey)}</p>
                <div className="mt-2 flex flex-wrap items-center justify-between gap-2">
                  <code className="text-[11px] text-[var(--mut)]">
                    {action.kind} · {action.enabled ? "enabled" : (action.reason ?? "disabled")}
                  </code>
                  <ComposerPrimaryAction
                    action={action}
                    onSend={() => log(`send:${state.id}`)}
                    onStop={() => log(`stop:${state.id}`)}
                    testId={`dev-primary-${state.id}`}
                  />
                </div>
              </article>
            );
          })}
        </div>
      </section>

      <section data-testid="composer-queue-samples" className="space-y-2">
        <h2 className="text-sm font-semibold">{t("mobile.devSample.composerQueueTitle")}</h2>
        <p className="text-xs text-[var(--mut)]">{t("mobile.devSample.composerQueueHint")}</p>
        <QueuedMessageActions
          items={QUEUE_ITEMS}
          steer="interrupt"
          running
          hasDraft
          onSteer={(item) => log(`steer:${item.id}`)}
          onRetract={(item) => log(`retract:${item.id}`)}
          onRecall={(item) => log(`recall:${item.id}`)}
        />
      </section>

      <p data-testid="composer-sample-log" className="text-xs text-[var(--mut)]">
        {lastAction === null
          ? t("mobile.devSample.composerLastActionNone")
          : t("mobile.devSample.composerLastAction", { action: lastAction })}
      </p>
    </div>
  );
}
