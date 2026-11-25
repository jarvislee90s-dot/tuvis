// T17：开发组件样板总入口（仅本地开发，不进入任何生产构建）。
//
// 设计依据 spec §8.4 / §8.5：样板页直接导入产品实际使用的 React 组件与 mobile.css，
// 只替换会话数据及事件回调。六种工作区布局不在样板里重画——生产应用本身就是布局
// 参考；本页只收起「表面角色、发送主位、问答骨架、外层执行段」四组共享件。
//
// 边界：
// - 生产组件（InteractiveCard / QuestionChoiceRow / QuestionNavigation /
//   ComposerPrimaryAction / QueuedMessageActions 等）与三个已交付 dev 样例
//   （SurfaceExamples / ComposerSamples / TurnActivitySamples；仅复用生产 CSS 或
//   生产组件）组合；不新增生产代码路径；
// - 固定静态夹具，不接 API、不写工作区偏好；问答只展示骨架，不含答题/提交链路；
// - 皮肤切换只改本页 documentElement 的 data-skin / dark 类，用于 320/360/720 与
//   六皮肤人工对照，不新增第七套生产皮肤，也不被生产入口引用；
// - 样板文案放在 dev 模块的 GALLERY_COPY（中英各一份），不写进全局 locale，
//   保证生产 mobile bundle 不出现 gallery 字符串。
import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import ComposerPrimaryAction from "../ComposerPrimaryAction";
import InteractiveCard from "../InteractiveCard";
import QueuedMessageActions, { type QueuedMessageItem } from "../QueuedMessageActions";
import QuestionChoiceRow from "../QuestionChoiceRow";
import QuestionNavigation, { QuestionProgress, QuestionStatus } from "../QuestionNavigation";
import { PRODUCTION_SKINS } from "../theme";
import ComposerSamples from "./ComposerSamples";
import { galleryCopyFor, type GalleryCopy } from "./gallery-copy";
import SurfaceExamples from "./SurfaceExamples";
import TurnActivitySamples from "./TurnActivitySamples";

const noop = () => undefined;

function isNightSkin(skin: string): boolean {
  return skin.startsWith("n");
}

function QuestionSkeletonSamples({ copy }: { copy: GalleryCopy }) {
  return (
    <div className="grid gap-3 lg:grid-cols-2">
      <InteractiveCard
        tone="question"
        testId="gallery-question-single"
        title={copy.singleTitle}
        pulsing={false}
      >
        <QuestionProgress current={2} total={3} />
        <p className="mt-2 text-sm font-medium">{copy.singlePrompt}</p>
        <div className="mt-2 space-y-1.5">
          <QuestionChoiceRow
            index={0}
            label={copy.optionA}
            description={copy.optionADesc}
            marker="radio"
            onClick={noop}
            testId="gallery-choice-radio"
          />
          <QuestionChoiceRow
            index={1}
            label={copy.optionB}
            description={copy.optionBDesc}
            marker="radio"
            checked
            onClick={noop}
            testId="gallery-choice-radio-checked"
          />
          <QuestionChoiceRow
            index={2}
            label={copy.optionC}
            description={copy.optionCDesc}
            marker="radio"
            onClick={noop}
            testId="gallery-choice-radio-third"
          />
        </div>
        <QuestionStatus tone="waiting" testId="gallery-question-status">
          {copy.waiting}
        </QuestionStatus>
        <p className="mt-2 text-[11px] text-[var(--mut)]">{copy.navHost}</p>
        <QuestionNavigation
          current={1}
          total={3}
          mode="host"
          onPrev={noop}
          onNext={noop}
          testId="gallery-question-nav-host"
        />
      </InteractiveCard>

      <InteractiveCard
        tone="question"
        testId="gallery-question-multi"
        title={copy.multiTitle}
        pulsing={false}
      >
        <QuestionProgress current={1} total={2} format="compact" />
        <p className="mt-2 text-sm font-medium">{copy.multiPrompt}</p>
        <div className="mt-2 space-y-1.5">
          <QuestionChoiceRow
            index={0}
            label={copy.multiOptionA}
            marker="checkbox"
            multiSelect
            checked
            onClick={noop}
            testId="gallery-choice-checkbox"
          />
          <QuestionChoiceRow
            index={1}
            label={copy.multiOptionB}
            marker="checkbox"
            multiSelect
            onClick={noop}
            testId="gallery-choice-checkbox-unchecked"
          />
        </div>
        <QuestionStatus tone="history" testId="gallery-question-history">
          {copy.history}
        </QuestionStatus>
        <p className="mt-2 text-[11px] text-[var(--mut)]">{copy.navSteps}</p>
        <QuestionNavigation
          current={0}
          total={4}
          mode="steps"
          onSelect={noop}
          canSelect={(index) => index <= 1}
          testId="gallery-question-nav-steps"
        />
        <p className="mt-2 text-[11px] text-[var(--mut)]">{copy.navReadonly}</p>
        <QuestionNavigation
          current={1}
          total={3}
          mode="steps"
          readOnly
          testId="gallery-question-readonly"
        />
      </InteractiveCard>
    </div>
  );
}

function ComposerStateSamples({ copy }: { copy: GalleryCopy }) {
  const nativeSteerItem: QueuedMessageItem = {
    id: "gallery-native-steer-item",
    state: "pending",
    position: 1,
    preview: copy.nativeSteerPreview,
  };
  const relayItems: QueuedMessageItem[] = [
    { id: "gallery-relay-sent", state: "sent", position: 1, preview: copy.relaySent },
    { id: "gallery-relay-next", state: "pending", position: 1, preview: copy.relayNext },
  ];
  return (
    <div className="grid gap-3 lg:grid-cols-3">
      <article
        data-testid="gallery-composer-sending"
        data-static-fixture="true"
        className="rounded-xl border border-[var(--stroke)] bg-[var(--surface-conversation)] p-3"
      >
        <p className="text-xs text-[var(--mut)]">{copy.sendingTitle}</p>
        <div className="mt-2">
          <ComposerPrimaryAction
            action={{ kind: "send", enabled: true }}
            sendBusy
            onSend={noop}
            onStop={noop}
            testId="gallery-primary-sending"
          />
        </div>
        <p className="mt-2 text-[11px] text-[var(--mut)]">{copy.sendingHint}</p>
      </article>

      <article
        data-testid="gallery-native-steer"
        data-static-fixture="true"
        className="rounded-xl border border-[var(--stroke)] bg-[var(--surface-conversation)] p-3"
      >
        <p className="text-xs text-[var(--mut)]">{copy.nativeSteerTitle}</p>
        <div className="mt-2">
          <QueuedMessageActions
            items={[nativeSteerItem]}
            steer="native"
            running
            hasDraft={false}
            onSteer={noop}
            onRetract={noop}
            onRecall={noop}
          />
        </div>
        <p className="mt-2 text-[11px] text-[var(--mut)]">{copy.nativeSteerHint}</p>
      </article>

      <article
        data-testid="gallery-relay-sample"
        data-static-fixture="true"
        className="rounded-xl border border-[var(--stroke)] bg-[var(--surface-conversation)] p-3"
      >
        <p className="text-xs text-[var(--mut)]">{copy.relayTitle}</p>
        <p className="status-good mt-1 text-xs">
          <span aria-hidden="true">●</span> {copy.relayState}
        </p>
        <div className="mt-2">
          <QueuedMessageActions
            items={relayItems}
            steer="native"
            running={false}
            hasDraft={false}
            onSteer={noop}
            onRetract={noop}
            onRecall={noop}
          />
        </div>
        <p className="mt-2 text-[11px] text-[var(--mut)]">{copy.relayHint}</p>
      </article>
    </div>
  );
}

function QuestionStateSamples({ copy }: { copy: GalleryCopy }) {
  return (
    <div className="grid gap-3 lg:grid-cols-2">
      <InteractiveCard
        tone="question"
        testId="gallery-question-freetext"
        title={copy.freetextTitle}
        pulsing={false}
        dataAttributes={{ "static-fixture": "true" }}
      >
        <p className="mt-1 text-sm font-medium">{copy.freetextPrompt}</p>
        <div className="mt-2 space-y-1.5">
          <QuestionChoiceRow
            index={0}
            label={copy.optionB}
            description={copy.optionBDesc}
            marker="radio"
            checked
            onClick={noop}
            testId="gallery-freetext-choice"
          />
        </div>
        <div className="mt-2" data-testid="gallery-question-freetext-inputwrap">
          <p className="mb-1 text-xs text-[var(--mut)]">{copy.freetextLabel}</p>
          <div className="flex gap-1.5">
            <input
              data-testid="gallery-question-freetext-input"
              aria-label={copy.freetextLabel}
              type="text"
              placeholder={copy.freetextPlaceholder}
              className="w-full rounded-lg border border-[var(--cb)] px-2.5 py-1.5 text-sm text-[var(--tx)] placeholder:text-[var(--mut)] focus:ring-2 focus:ring-[var(--btnp)] focus:outline-none"
            />
            <button
              type="button"
              data-testid="gallery-question-freetext-send"
              className="shrink-0 rounded-full bg-[var(--btnp)] px-3 py-1.5 text-sm font-medium text-[var(--btnpt)] disabled:opacity-40"
            >
              {copy.freetextSend}
            </button>
          </div>
        </div>
        <QuestionStatus tone="waiting" testId="gallery-question-freetext-status">
          {copy.freetextWaiting}
        </QuestionStatus>
      </InteractiveCard>

      <InteractiveCard
        tone="question"
        mode="multi-confirm"
        testId="gallery-question-review"
        title={copy.reviewTitle}
        pulsing={false}
        dataAttributes={{ "static-fixture": "true" }}
      >
        <QuestionProgress current={2} total={2} />
        <p className="mt-1 text-xs text-[var(--tx)]">{copy.reviewHint}</p>
        <div data-testid="gallery-question-review-answers" className="mt-2 space-y-1">
          <div className="text-xs">
            <span className="text-[var(--tx)]">{copy.reviewAnswer1}</span>
          </div>
          <div className="text-xs">
            <span className="text-[var(--tx)]">{copy.reviewAnswer2}</span>
          </div>
        </div>
        <div className="mt-2 space-y-1.5">
          <button
            type="button"
            data-testid="gallery-review-submit"
            className="w-full rounded-full bg-[var(--btnp)] px-3 py-1.5 text-xs font-medium text-[var(--btnpt)] hover:bg-[var(--btnp)]"
          >
            {copy.reviewSubmit}
          </button>
          <button
            type="button"
            data-testid="gallery-review-back"
            className="w-full rounded-full bg-[var(--btnp)]/10 px-3 py-1.5 text-xs text-[var(--tx)] hover:bg-[var(--btnp)]/20"
          >
            {copy.reviewBack}
          </button>
          <button
            type="button"
            data-testid="gallery-review-cancel"
            className="w-full rounded-full bg-[var(--cb)] px-3 py-1.5 text-xs text-[var(--mut)] hover:bg-[var(--cb)]"
          >
            {copy.reviewCancel}
          </button>
        </div>
      </InteractiveCard>

      <InteractiveCard
        tone="question"
        testId="gallery-question-failure"
        title={copy.failureTitle}
        pulsing={false}
        dataAttributes={{ "static-fixture": "true" }}
      >
        <QuestionStatus tone="error" testId="gallery-question-failure-status">
          {copy.failureText}
        </QuestionStatus>
        <QuestionStatus tone="warning" testId="gallery-question-failure-hint">
          {copy.failureHint}
        </QuestionStatus>
      </InteractiveCard>

      <InteractiveCard
        tone="question"
        testId="gallery-question-unknown"
        title={copy.unknownTitle}
        pulsing={false}
        dataAttributes={{ "static-fixture": "true" }}
      >
        <QuestionStatus tone="warning" testId="gallery-question-unknown-status">
          {copy.unknownText}
        </QuestionStatus>
        <p className="mt-1 text-xs text-[var(--mut)]">{copy.unknownHint}</p>
      </InteractiveCard>

      <InteractiveCard
        tone="question"
        testId="gallery-question-success"
        title={copy.successTitle}
        pulsing={false}
        dataAttributes={{ "static-fixture": "true" }}
      >
        <QuestionStatus tone="success" testId="gallery-question-success-status">
          {copy.successText}
        </QuestionStatus>
        <p className="mt-1 text-xs text-[var(--mut)]">{copy.successHint}</p>
      </InteractiveCard>
    </div>
  );
}

export default function RemoteUiGallery() {
  const { i18n } = useTranslation();
  const copy = galleryCopyFor(i18n.language);
  const [dark, setDark] = useState(() =>
    typeof document === "undefined" ? false : document.documentElement.classList.contains("dark")
  );
  const [skin, setSkin] = useState<string>(() =>
    typeof document === "undefined" ? "" : (document.documentElement.dataset.skin ?? "")
  );

  useEffect(() => {
    if (typeof document === "undefined") return;
    document.documentElement.classList.toggle("dark", dark);
  }, [dark]);

  useEffect(() => {
    if (typeof document === "undefined") return;
    if (skin === "") delete document.documentElement.dataset.skin;
    else document.documentElement.dataset.skin = skin;
  }, [skin]);

  const selectSkin = (next: string) => {
    setSkin(next);
    setDark(isNightSkin(next));
  };

  const zhActive = i18n.language.startsWith("zh");

  return (
    <div
      id="remote-ui-gallery"
      className="min-h-dvh bg-[var(--pg)] [font-family:var(--font-ui)] text-[var(--tx)]"
    >
      <header className="sticky top-0 z-10 space-y-3 border-b border-[var(--stroke)] bg-[var(--cbg)] px-4 py-3">
        <div className="space-y-1">
          <h1 className="text-base font-semibold">{copy.title}</h1>
          <p className="text-xs text-[var(--mut)]">{copy.hint}</p>
        </div>
        <div className="flex flex-wrap items-center gap-2 text-xs">
          <span className="text-[var(--mut)]">{copy.theme}</span>
          <button
            type="button"
            data-testid="gallery-theme-light"
            aria-pressed={!dark}
            onClick={() => setDark(false)}
            className="ui-button"
          >
            {copy.themeLight}
          </button>
          <button
            type="button"
            data-testid="gallery-theme-dark"
            aria-pressed={dark}
            onClick={() => setDark(true)}
            className="ui-button"
          >
            {copy.themeDark}
          </button>
          <span className="ml-2 text-[var(--mut)]">{copy.skin}</span>
          <button
            type="button"
            data-testid="gallery-skin-default"
            aria-pressed={skin === ""}
            onClick={() => setSkin("")}
            className="ui-button"
          >
            {copy.skinDefault}
          </button>
          {PRODUCTION_SKINS.map((candidate) => (
            <button
              key={candidate}
              type="button"
              data-testid={`gallery-skin-${candidate}`}
              aria-pressed={skin === candidate}
              onClick={() => selectSkin(candidate)}
              className="ui-button"
            >
              {candidate}
            </button>
          ))}
          <span className="ml-2 text-[var(--mut)]">{copy.language}</span>
          <button
            type="button"
            data-testid="gallery-lang-zh"
            aria-pressed={zhActive}
            onClick={() => void i18n.changeLanguage("zh")}
            className="ui-button"
          >
            中文
          </button>
          <button
            type="button"
            data-testid="gallery-lang-en"
            aria-pressed={!zhActive}
            onClick={() => void i18n.changeLanguage("en")}
            className="ui-button"
          >
            English
          </button>
        </div>
      </header>

      <main className="space-y-8 px-2 py-4">
        <section data-testid="gallery-surfaces" className="space-y-2">
          <h2 className="px-2 text-sm font-semibold">{copy.surfaces}</h2>
          <SurfaceExamples />
        </section>

        <section data-testid="gallery-composer" className="space-y-2">
          <h2 className="px-2 text-sm font-semibold">{copy.composer}</h2>
          <ComposerSamples />
        </section>

        <section data-testid="gallery-composer-states" className="space-y-2">
          <h2 className="px-2 text-sm font-semibold">{copy.composerStates}</h2>
          <div className="px-2">
            <ComposerStateSamples copy={copy} />
          </div>
        </section>

        <section data-testid="gallery-questions" className="space-y-2">
          <div className="space-y-1 px-2">
            <h2 className="text-sm font-semibold">{copy.questions}</h2>
            <p className="text-xs text-[var(--mut)]">{copy.questionStatic}</p>
            <p
              data-testid="gallery-question-composition-note"
              className="text-xs text-[var(--mut)]"
            >
              {copy.questionCompositionNote}
            </p>
          </div>
          <div className="space-y-3 px-2">
            <QuestionSkeletonSamples copy={copy} />
            <QuestionStateSamples copy={copy} />
          </div>
        </section>

        <section data-testid="gallery-turn-activity" className="space-y-2">
          <h2 className="px-2 text-sm font-semibold">{copy.turnActivity}</h2>
          <TurnActivitySamples />
        </section>
      </main>
    </div>
  );
}
