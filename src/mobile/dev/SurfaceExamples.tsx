// 开发样板：表面与共享交互样式（T01，2026-11-25）
//
// 用途：T17 接入本地开发组件样板入口，供浅深、六皮肤、降低透明度与键盘焦点对照。
// 边界：只消费生产 mobile.css 导出的角色变量、基色变量与共享类（surface-* /
// frosted-* / message-body / ui-*），内容全部为静态样例；不接 API、不读写
// localStorage、不设置 data-skin，也不被生产入口 src/mobile/main.tsx / App.tsx 引用。
import { useTranslation } from "react-i18next";

export default function SurfaceExamples() {
  const { t } = useTranslation();

  return (
    <div className="space-y-5 bg-[var(--surface-canvas)] p-4 text-[var(--tx)]">
      <header className="space-y-1">
        <h1 className="text-base font-semibold">{t("mobile.devSample.title")}</h1>
        <p className="text-xs text-[var(--mut)]">{t("mobile.devSample.hint")}</p>
      </header>

      {/* 操作层：顶栏磨砂 */}
      <section className="space-y-2">
        <h2 className="text-[11px] font-semibold tracking-wide text-[var(--mut)] uppercase">
          {t("mobile.devSample.topBar")}
        </h2>
        <div className="frosted-bar flex items-center gap-2 rounded-xl px-3 py-2">
          <span
            className="grid h-6 w-6 place-items-center rounded-md border border-[var(--stroke)] bg-[var(--cbg)] text-[10px] font-bold"
            aria-hidden="true"
          >
            T
          </span>
          <span className="text-sm font-semibold">{t("app.title")}</span>
          <span className="ml-auto text-xs text-[var(--mut)]">{t("mobile.devSample.online")}</span>
        </div>
      </section>

      {/* 看板：承载面比对话暗一档 */}
      <section className="space-y-2">
        <h2 className="text-sm font-semibold">{t("mobile.devSample.boardTitle")}</h2>
        <p className="text-xs text-[var(--mut)]">{t("mobile.devSample.boardHint")}</p>
        <div className="surface-board space-y-2 rounded-xl border border-[var(--stroke)] p-3">
          <article className="rounded-lg border border-[var(--stroke)] bg-[var(--cbg)] p-3">
            <div className="flex items-center gap-2">
              <span className="h-2 w-2 rounded-full bg-[var(--tx)]" aria-hidden="true" />
              <span className="text-xs font-semibold">Codex</span>
              <span className="ml-auto text-[10px] text-[var(--mut)]">
                {t("mobile.devSample.sessionMeta")}
              </span>
            </div>
            <p className="mt-1 text-sm font-medium">{t("mobile.devSample.sessionTitle")}</p>
            <p className="status-waiting mt-1 text-xs">
              <span aria-hidden="true">●</span> {t("mobile.status.waiting")}
            </p>
          </article>
          <article className="rounded-lg border border-[var(--stroke)] bg-[var(--cbg)] p-3">
            <div className="flex items-center gap-2">
              <span className="h-2 w-2 rounded-full bg-[var(--tx)]" aria-hidden="true" />
              <span className="text-xs font-semibold">Claude</span>
              <span className="ml-auto text-[10px] text-[var(--mut)]">
                {t("mobile.devSample.sessionMeta")}
              </span>
            </div>
            <p className="mt-1 text-sm font-medium">{t("mobile.devSample.sessionTitle")}</p>
            <p className="status-warn mt-1 text-xs">
              <span aria-hidden="true">●</span> {t("mobile.status.processing")}
            </p>
          </article>
        </div>
      </section>

      {/* 对话：正文保持平面，输入区磨砂 */}
      <section className="space-y-2">
        <h2 className="text-sm font-semibold">{t("mobile.devSample.conversationTitle")}</h2>
        <p className="text-xs text-[var(--mut)]">{t("mobile.devSample.conversationHint")}</p>
        <div className="surface-conversation space-y-3 rounded-xl border border-[var(--stroke)] p-3">
          <p className="surface-tint ml-auto max-w-[85%] rounded-xl border border-[var(--stroke)] px-3 py-2 text-xs">
            {t("mobile.devSample.userMessage")}
          </p>
          <div className="message-body text-sm leading-relaxed">
            {t("mobile.devSample.assistantMessage")}
          </div>
          <div className="frosted-composer rounded-xl p-2">
            <p className="px-1 py-2 text-xs text-[var(--mut)]">
              {t("mobile.devSample.composerPlaceholder")}
            </p>
            <div className="mt-2 flex flex-wrap items-center gap-2">
              <button type="button" className="ui-button">
                {t("mobile.devSample.buttonNormal")}
              </button>
              <button type="button" className="ui-button ui-button--primary">
                {t("mobile.devSample.buttonPrimary")}
              </button>
              <button type="button" className="ui-button ui-button--danger">
                {t("mobile.devSample.buttonStop")}
              </button>
            </div>
          </div>
        </div>
      </section>

      {/* 详情：次级底色承载预览 */}
      <section className="space-y-2">
        <h2 className="text-sm font-semibold">{t("mobile.devSample.detailTitle")}</h2>
        <p className="text-xs text-[var(--mut)]">{t("mobile.devSample.detailHint")}</p>
        <div className="surface-detail rounded-xl border border-[var(--stroke)] p-3">
          <div className="rounded-lg border border-[var(--stroke)] bg-[var(--cbg)] p-3">
            <div className="flex items-center gap-2 text-xs">
              <span className="font-mono">{t("mobile.devSample.fileName")}</span>
              <span className="ml-auto text-[10px] text-[var(--mut)]">
                {t("mobile.devSample.fileMeta")}
              </span>
            </div>
            <pre className="surface-tint mt-2 overflow-x-auto rounded-md p-2 font-mono text-[10px] whitespace-pre-wrap text-[var(--mut)]">
              {"--surface-board\n--surface-conversation\n--surface-detail"}
            </pre>
          </div>
        </div>
      </section>

      {/* 浮层：磨砂 + 选中页签 + 状态语义 */}
      <section className="space-y-2">
        <h2 className="text-sm font-semibold">{t("mobile.devSample.overlayTitle")}</h2>
        <p className="text-xs text-[var(--mut)]">{t("mobile.devSample.overlayHint")}</p>
        <div className="surface-overlay rounded-xl border border-[var(--stroke)] p-3">
          <div className="frosted-overlay mx-auto max-w-sm rounded-xl p-3">
            <div className="flex items-center justify-between gap-2">
              <h3 className="text-sm font-semibold">{t("mobile.devSample.sheetTitle")}</h3>
              <span className="text-[10px] text-[var(--mut)]">
                {t("mobile.devSample.sheetScope")}
              </span>
            </div>
            <p className="mt-1 text-xs text-[var(--mut)]">{t("mobile.devSample.sheetBody")}</p>
            <div className="mt-3 flex items-center gap-1 rounded-lg border border-[var(--stroke)] p-1">
              <button type="button" className="ui-tab flex-1" aria-pressed="true">
                {t("mobile.devSample.tabDay")}
              </button>
              <button type="button" className="ui-tab flex-1" aria-pressed="false">
                {t("mobile.devSample.tabNight")}
              </button>
            </div>
            <div className="mt-3 space-y-1">
              <p className="text-[11px] font-semibold text-[var(--mut)]">
                {t("mobile.devSample.statusTitle")}
              </p>
              <div className="grid grid-cols-2 gap-1 text-xs">
                <span className="status-good">
                  <span aria-hidden="true">●</span> {t("mobile.status.finished")}
                </span>
                <span className="status-warn">
                  <span aria-hidden="true">●</span> {t("mobile.status.processing")}
                </span>
                <span className="status-waiting">
                  <span aria-hidden="true">●</span> {t("mobile.status.waiting")}
                </span>
                <span className="status-danger">
                  <span aria-hidden="true">●</span> {t("mobile.devSample.statusFailed")}
                </span>
              </div>
            </div>
          </div>
        </div>
      </section>
    </div>
  );
}
