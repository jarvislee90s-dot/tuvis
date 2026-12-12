// T17：开发组件样板总入口（仅本地开发，不进入任何生产构建）。
//
// 设计依据 spec §8.4 / §8.5：样板页直接导入产品实际使用的 React 组件与 mobile.css，
// 只替换会话数据及事件回调。六种工作区布局不在样板里重画——生产应用本身就是布局
// 参考；本页收起「表面角色、发送主位、问答骨架、外层执行段」四组共享件，并在
// C10 追加一组真实 MessageComposer / SessionOptionsSlot / QuestionCard 对照。
//
// 边界：
// - 生产组件（InteractiveCard / QuestionChoiceRow / QuestionNavigation /
//   ComposerPrimaryAction / QueuedMessageActions 等）与三个已交付 dev 样例
//   （SurfaceExamples / ComposerSamples / TurnActivitySamples；仅复用生产 CSS 或
//   生产组件）组合；不新增生产代码路径；
// - 固定静态夹具，不连宿主、不写工作区偏好；真实取数组件只在浏览器 Gallery 通过
//   页面级 fetch 夹具取数，POST 返回可预期的静态回执，链路不落到生产宿主；
// - 皮肤切换只改本页 documentElement 的 data-skin / dark 类，用于 320/360/720 与
//   六皮肤人工对照，不新增第七套生产皮肤，也不被生产入口引用；
// - 样板文案放在 dev 模块的 GALLERY_COPY（中英各一份），不写进全局 locale，
//   保证生产 mobile bundle 不出现 gallery 字符串。
import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import i18n from "@/i18n";
import type { QuestionInfoView } from "../api";
import ComposerPrimaryAction from "../ComposerPrimaryAction";
import InteractiveCard from "../InteractiveCard";
import MessageComposer from "../MessageComposer";
import QueuedMessageActions, { type QueuedMessageItem } from "../QueuedMessageActions";
import QuestionDock from "../QuestionDock";
import QuestionCard from "../QuestionCard";
import QuestionChoiceRow from "../QuestionChoiceRow";
import QuestionNavigation, { QuestionProgress, QuestionStatus } from "../QuestionNavigation";
import SessionOptionsSlot, { ZCODE_OPTION_KEYS, type SessionOption } from "../SessionOptions";
import { PRODUCTION_SKINS } from "../theme";
import ZcodePendingCard from "../ZcodePendingCard";
import ComposerSamples from "./ComposerSamples";
import { galleryCopyFor, type GalleryCopy } from "./gallery-copy";
import SurfaceExamples from "./SurfaceExamples";
import TurnActivitySamples from "./TurnActivitySamples";

const noop = () => undefined;

/** 只在真实浏览器打开 gallery.html 时启用网络夹具；jsdom 验收用例（路径 "/"）
 *  不渲染真实取数组件，保持「样板自身不发 API 请求」的既有断言。 */
const GALLERY_BROWSER =
  typeof window !== "undefined" && /\/gallery\.html$/.test(window.location.pathname);

const GALLERY_COMPOSER_ENABLED = "gallery-composer-enabled";
const GALLERY_COMPOSER_DISABLED = "gallery-composer-disabled";

function galleryJson(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

function questionFixtureFor(sessionId: string): QuestionInfoView {
  const copy = galleryCopyFor(i18n.language);
  const option = (label: string, description: string) => ({ label, description });
  const singleQuestion = {
    header: copy.questionHeader,
    question: copy.singlePrompt,
    multiSelect: false,
    options: [
      option(copy.optionA, copy.optionADesc),
      option(copy.optionB, copy.optionBDesc),
      option(copy.optionC, copy.optionCDesc),
    ],
  };
  const base: QuestionInfoView = {
    available: true,
    answerable: true,
    freeText: false,
    questions: [singleQuestion],
    screen: {
      heading: copy.singlePrompt,
      checked: [false, true, false],
      freeText: null,
      freeTextPresent: false,
    },
  };
  switch (sessionId) {
    case "gallery-question-single":
      return base;
    case "gallery-c12-opencode": {
      if (!new URLSearchParams(window.location.search).has("long")) return base;
      return {
        ...base,
        questions: [
          {
            ...singleQuestion,
            options: Array.from({ length: 12 }, (_, index) => {
              const choice = singleQuestion.options[index % singleQuestion.options.length];
              return { ...choice, label: `${choice.label} · ${index + 1}` };
            }),
          },
        ],
        screen: null,
      };
    }
    case "gallery-question-group":
      return {
        available: true,
        answerable: true,
        freeText: true,
        multiQuestion: true,
        navBoth: true,
        questions: [
          singleQuestion,
          {
            header: copy.questionHeader,
            question: copy.groupSecondPrompt,
            multiSelect: false,
            options: [
              option(copy.multiOptionA, copy.multiOptionADesc),
              option(copy.multiOptionB, copy.multiOptionBDesc),
            ],
          },
        ],
        screen: {
          heading: copy.singlePrompt,
          checked: [false, true, false],
          freeText: null,
          freeTextPresent: false,
        },
      };
    case "gallery-question-multi":
      return {
        available: true,
        answerable: true,
        freeText: false,
        questions: [
          {
            header: copy.questionHeader,
            question: copy.multiPrompt,
            multiSelect: true,
            options: [
              option(copy.multiOptionA, copy.multiOptionADesc),
              option(copy.multiOptionB, copy.multiOptionBDesc),
            ],
          },
        ],
        screen: {
          heading: copy.multiPrompt,
          checked: [true, false],
          freeText: null,
          freeTextPresent: false,
        },
      };
    case "gallery-question-free":
      return {
        available: true,
        answerable: true,
        freeText: true,
        questions: [singleQuestion],
        screen: {
          heading: copy.singlePrompt,
          checked: [false, true, false],
          freeText: copy.freetextAnswer,
          freeTextPresent: true,
        },
      };
    case "gallery-question-readonly":
      return {
        available: true,
        answerable: false,
        freeText: false,
        questions: [singleQuestion],
      };
    case "gallery-question-error":
      return { ...base, screen: null };
    default:
      return { available: false, questions: [] };
  }
}

let galleryFixturesInstalled = false;

/** 用固定静态夹具喂真实组件的 GET 数据：不连宿主、不写存储；POST 一律返回
 *  可预期的静态失败或受理回执，供错误态对照。 */
function installGalleryFetchFixtures(): void {
  if (!GALLERY_BROWSER || galleryFixturesInstalled) return;
  galleryFixturesInstalled = true;
  const originalFetch = window.fetch.bind(window);
  window.fetch = async (input: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
    const raw =
      typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
    const url = new URL(raw, window.location.origin);
    if (!url.pathname.startsWith("/m/api/v1/")) return originalFetch(input, init);
    const sessionId = url.searchParams.get("session_id") ?? "";
    const copy = galleryCopyFor(i18n.language);

    if (url.pathname === "/m/api/v1/session-send-info") {
      if (sessionId === GALLERY_COMPOSER_DISABLED) {
        return galleryJson({
          injectable: false,
          reasonCode: "capability_unverified",
          reason: copy.composerDisabledReason,
        });
      }
      return galleryJson({
        injectable: true,
        channels: ["tmux"],
        visibility: "realtime",
      });
    }
    if (url.pathname === "/m/api/v1/channel") {
      return galleryJson({ via: "lan", limited: false, est_mbps_down: 120, est_mbps_up: 20 });
    }
    if (url.pathname === "/m/api/v1/session-queue") {
      return galleryJson({ items: [] });
    }
    if (url.pathname === "/m/api/v1/session-approve-options") {
      return galleryJson({
        available: false,
        options: [],
        verifiedWith: "gallery",
        currentVersion: null,
        drift: false,
      });
    }
    if (url.pathname === "/m/api/v1/session-question") {
      return galleryJson(questionFixtureFor(sessionId));
    }
    if (url.pathname === "/m/api/v1/session-question/answer") {
      let posted: Record<string, unknown>;
      try {
        posted = JSON.parse(String(init?.body ?? "{}")) as Record<string, unknown>;
      } catch {
        posted = {};
      }
      if (posted.sessionId === "gallery-question-error") {
        return galleryJson({ status: "failed", error: copy.questionErrorText });
      }
      return galleryJson({ status: "key_sent", done: false });
    }
    return galleryJson({ error: "gallery_static_fixture" }, 404);
  };
}

installGalleryFetchFixtures();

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
          <QuestionChoiceRow
            index={3}
            label={copy.optionDisabled}
            description={copy.optionDisabledDesc}
            marker="radio"
            disabled
            onClick={noop}
            testId="gallery-choice-radio-disabled"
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
              className="w-full rounded-lg border border-[var(--control-edge)] bg-[var(--surface-conversation)] px-2.5 py-1.5 text-sm text-[var(--tx)] placeholder:text-[var(--mut)] focus:ring-2 focus:ring-[var(--focus-ring)] focus:outline-none"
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

function RealComponentSamples({ copy }: { copy: GalleryCopy }) {
  const { i18n } = useTranslation();
  const editableOptions: readonly SessionOption[] = [
    {
      key: ZCODE_OPTION_KEYS.model,
      label: copy.optionModel,
      current: copy.optionModelCurrent,
      availability: "editable",
      choices: [
        { value: "claude-sonnet-4.5", label: copy.optionModelCurrent },
        { value: "claude-opus-4.1", label: copy.optionModelAlt },
      ],
    },
    {
      key: ZCODE_OPTION_KEYS.thought,
      label: copy.optionThought,
      current: copy.optionThoughtCurrent,
      availability: "editable",
      choices: [
        { value: "standard", label: copy.optionThoughtCurrent },
        { value: "extended", label: copy.optionThoughtAlt },
      ],
    },
    {
      key: ZCODE_OPTION_KEYS.collaboration,
      label: copy.optionCollab,
      current: copy.optionCollabCurrent,
      availability: "editable",
      choices: [
        { value: "default", label: copy.optionCollabCurrent },
        { value: "yolo", label: copy.optionCollabWidened },
      ],
    },
  ];

  const widenedOptions: readonly SessionOption[] = [
    {
      key: ZCODE_OPTION_KEYS.model,
      label: copy.optionModel,
      current: copy.optionModelAlt,
      availability: "editable",
      choices: [
        { value: "claude-sonnet-4.5", label: copy.optionModelCurrent },
        { value: "claude-opus-4.1", label: copy.optionModelAlt },
      ],
    },
    {
      key: ZCODE_OPTION_KEYS.thought,
      label: copy.optionThought,
      current: copy.optionThoughtCurrent,
      availability: "editable",
      choices: [{ value: "standard", label: copy.optionThoughtCurrent }],
    },
    {
      key: ZCODE_OPTION_KEYS.collaboration,
      label: copy.optionCollab,
      current: copy.optionCollabWidened,
      availability: "editable",
      choices: [{ value: "yolo", label: copy.optionCollabWidened }],
    },
    {
      key: "zcode.permission",
      label: copy.optionPermission,
      current: copy.optionPermissionCurrent,
      availability: "readOnly",
      choices: [],
      reason: copy.optionPermissionReason,
    },
    {
      key: ZCODE_OPTION_KEYS.provider,
      label: copy.optionProvider,
      current: null,
      availability: "unavailable",
      choices: [],
      reason: copy.optionProviderReason,
    },
  ];

  const applySample = async (changes: readonly { key: string; value: string }[]) =>
    changes.map((change) => ({
      key: change.key,
      state: "confirmed" as const,
      message: null,
    }));

  const questionCases = [
    {
      id: "gallery-question-single",
      label: copy.realQuestionSingle,
      hint: copy.realQuestionSingleHint,
    },
    {
      id: "gallery-question-multi",
      label: copy.realQuestionMulti,
      hint: copy.realQuestionMultiHint,
    },
    {
      id: "gallery-question-group",
      label: copy.realQuestionGroup,
      hint: copy.realQuestionGroupHint,
    },
    {
      id: "gallery-question-free",
      label: copy.realQuestionFree,
      hint: copy.realQuestionFreeHint,
    },
    {
      id: "gallery-question-readonly",
      label: copy.realQuestionReadonly,
      hint: copy.realQuestionReadonlyHint,
    },
    {
      id: "gallery-question-error",
      label: copy.realQuestionError,
      hint: copy.realQuestionErrorHint,
    },
  ];

  return (
    <div className="space-y-3">
      <p className="px-2 text-xs text-[var(--mut)]">{copy.realComponentsHint}</p>

      <div className="space-y-3 px-2">
        <article
          data-testid="gallery-real-composer-enabled"
          className="rounded-xl border border-[var(--stroke)] bg-[var(--surface-conversation)] p-2"
        >
          <p className="px-1 pt-1 text-xs font-medium">{copy.realComposerTitle}</p>
          <p className="px-1 pb-2 text-[11px] text-[var(--mut)]">{copy.realComposerHint}</p>
          <div className="overflow-hidden rounded-lg border border-[var(--stroke)] bg-[var(--surface-conversation)]">
            <MessageComposer session={{ id: GALLERY_COMPOSER_ENABLED, status: "idle" }} />
          </div>
        </article>

        <article
          data-testid="gallery-real-composer-disabled"
          className="rounded-xl border border-[var(--stroke)] bg-[var(--surface-conversation)] p-2"
        >
          <p className="px-1 pt-1 text-xs font-medium">{copy.realComposerDisabledTitle}</p>
          <p className="px-1 pb-2 text-[11px] text-[var(--mut)]">{copy.realComposerDisabledHint}</p>
          <div className="overflow-hidden rounded-lg border border-[var(--stroke)] bg-[var(--surface-conversation)]">
            <MessageComposer session={{ id: GALLERY_COMPOSER_DISABLED, status: "waiting" }} />
          </div>
        </article>

        <article
          data-testid="gallery-real-session-options"
          className="rounded-xl border border-[var(--stroke)] bg-[var(--surface-conversation)] p-2"
        >
          <p className="px-1 pt-1 text-xs font-medium">{copy.realOptionsTitle}</p>
          <p className="px-1 pb-2 text-[11px] text-[var(--mut)]">{copy.realOptionsHint}</p>
          <div className="composer-toolbar flex items-center gap-2 rounded-lg border border-[var(--stroke)] bg-[var(--surface-conversation)] px-2 py-2">
            <SessionOptionsSlot
              sessionId="gallery-options-main"
              toolLabel="ZCode"
              sessionLabel={copy.realOptionsSessionLabel}
              options={editableOptions}
              onApply={applySample}
            />
          </div>
        </article>

        <article
          data-testid="gallery-real-session-options-widened"
          className="rounded-xl border border-[var(--stroke)] bg-[var(--surface-conversation)] p-2"
        >
          <p className="px-1 pt-1 text-xs font-medium">{copy.realOptionsWidenedTitle}</p>
          <p className="px-1 pb-2 text-[11px] text-[var(--mut)]">{copy.realOptionsWidenedHint}</p>
          <div className="composer-toolbar flex items-center gap-2 rounded-lg border border-[var(--stroke)] bg-[var(--surface-conversation)] px-2 py-2">
            <SessionOptionsSlot
              sessionId="gallery-options-widened"
              toolLabel="ZCode"
              sessionLabel={copy.realOptionsSessionLabel}
              options={widenedOptions}
              onApply={applySample}
            />
          </div>
        </article>

        <div className="space-y-2">
          <p className="px-1 text-xs font-medium">{copy.realQuestionsTitle}</p>
          <p className="px-1 text-[11px] text-[var(--mut)]">{copy.realQuestionsHint}</p>
          <div className="space-y-2">
            {questionCases.map((questionCase) => (
              <article
                key={questionCase.id}
                data-testid={`gallery-real-${questionCase.id.replace("gallery-", "")}`}
                data-static-fixture="true"
                className="rounded-xl border border-[var(--stroke)] bg-[var(--surface-conversation)] p-2"
              >
                <p className="px-1 pt-1 text-[11px] font-medium">{questionCase.label}</p>
                <p className="px-1 pb-1 text-[10px] text-[var(--mut)]">{questionCase.hint}</p>
                <QuestionCard
                  key={`${questionCase.id}-${i18n.language}`}
                  session={{ id: questionCase.id, status: "waiting" }}
                />
              </article>
            ))}
          </div>
        </div>
      </div>
    </div>
  );
}

function SameQuestionComparison() {
  const { i18n } = useTranslation();
  const sessionId = "gallery-c12-opencode";
  const [question] = questionFixtureFor(sessionId).questions;
  const enabled = { enabled: true, reasonCode: null } as const;
  const unavailable = { enabled: false, reasonCode: "needs_evidence" } as const;

  return (
    <main
      data-testid="gallery-c12-comparison"
      className="min-h-dvh space-y-3 bg-[var(--pg)] p-3 text-[var(--tx)]"
    >
      <section aria-label="OpenCode">
        <h2 className="mb-1 text-sm font-semibold">OpenCode</h2>
        <QuestionDock
          pendingKey={sessionId}
          testId="gallery-opencode-dock"
          controlPrefix="gallery-opencode-sheet"
        >
          <QuestionCard key={i18n.language} session={{ id: sessionId, status: "waiting" }} />
        </QuestionDock>
      </section>
      <section aria-label="ZCode">
        <h2 className="mb-1 text-sm font-semibold">ZCode</h2>
        <QuestionDock
          pendingKey="gallery-c12-question"
          testId="gallery-zcode-dock"
          controlPrefix="gallery-zcode-sheet"
        >
          <ZcodePendingCard
            sessionId="gallery-c12-zcode"
            generation={1}
            revision={1}
            gateReason={null}
            submitting={false}
            capabilities={{
              send: unavailable,
              singleSelect: enabled,
              multiSelect: unavailable,
              freeText: unavailable,
              interrupt: unavailable,
              approvalReply: unavailable,
              model: unavailable,
              thoughtLevel: unavailable,
              queueEdit: unavailable,
              queueNow: unavailable,
              queueResume: unavailable,
              mode: unavailable,
            }}
            pending={{
              interactionId: "gallery-c12-question",
              kind: "userInput",
              anchorRowId: 1,
              toolCallId: "gallery-c12-call",
              createdAt: 0,
              summary: question.question,
              toolName: "AskUserQuestion",
              schemaInteraction: "AskUserQuestion",
              sensitive: false,
              autoResolution: false,
              autoResolutionState: null,
              answerable: true,
              questions: [
                {
                  header: question.header ?? "",
                  questionText: question.question,
                  multiSelect: false,
                  freeTextAllowed: false,
                  options: question.options.map((option, index) => ({
                    value: `option-${index}`,
                    label: option.label,
                    description: option.description ?? null,
                    preview: null,
                  })),
                },
              ],
              options: [],
              detail: null,
              detailTruncated: false,
            }}
            submit={async () => ({
              actionId: "gallery-c12-action",
              sessionId: "gallery-c12-zcode",
              generation: 1,
              state: "accepted",
              reasonCode: null,
            })}
          />
        </QuestionDock>
      </section>
    </main>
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

  if (GALLERY_BROWSER && new URLSearchParams(window.location.search).get("view") === "c12") {
    return <SameQuestionComparison />;
  }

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

        {GALLERY_BROWSER && (
          <section data-testid="gallery-real-components" className="space-y-2">
            <h2 className="px-2 text-sm font-semibold">{copy.realComponents}</h2>
            <RealComponentSamples copy={copy} />
          </section>
        )}

        <section data-testid="gallery-turn-activity" className="space-y-2">
          <h2 className="px-2 text-sm font-semibold">{copy.turnActivity}</h2>
          <TurnActivitySamples />
        </section>
      </main>
    </div>
  );
}
