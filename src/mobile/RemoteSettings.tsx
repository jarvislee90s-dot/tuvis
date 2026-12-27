// S1–S5：基本设置、远程外观、唯一实时预览与显式主机保存。
import {
  useEffect,
  useReducer,
  useRef,
  useState,
  useSyncExternalStore,
  type CSSProperties,
  type ReactNode,
} from "react";
import { ArrowLeft, ChevronRight, FileText, LayoutGrid, Send } from "lucide-react";
import ReactMarkdown from "react-markdown";
import remarkGfm from "remark-gfm";
import i18n from "@/i18n";
import { ApiError, currentConfirmedHostId, fetchUiConfig, saveUiConfig } from "./api";
import { MessageActionRow } from "./MessageActionRow";
import { TOOL_BRAND_COLORS, TOOL_BRAND_COLORS_DARK } from "./board-logic";
import {
  REMOTE_TEXT_SIZES,
  REMOTE_UI_SCALES,
  beginRemoteAppearanceSave,
  currentRemoteAppearanceMutationVersion,
  currentRemoteAppearanceScope,
  currentRemoteAppearanceState,
  finishRemoteAppearanceSave,
  fontScaleFromTextSize,
  reconcileRemoteAppearanceFromHost,
  remoteAppearanceIsDirty,
  subscribeRemoteAppearance,
  updateRemoteAppearance,
  type RemoteAppearanceSnapshot,
  type RemoteAppearanceTheme,
  type RemoteTextSize,
  type RemoteUiScale,
} from "./remote-appearance";
import {
  currentRemotePreferences,
  type MessageReadingPreferences,
  MESSAGE_TIMES,
  MESSAGE_TIME_RANGES,
  subscribeRemotePreferences,
  updateRemotePreferences,
} from "./remote-preferences";
import {
  ACCENT_NAME_KEYS,
  DAY_SKINS,
  FONT_NAME_KEYS,
  NIGHT_SKINS,
  UI_ACCENTS,
  UI_FONTS,
  UI_RADII,
  resolveRemoteTheme,
  type UiAccent,
} from "./theme";

const THEMES: readonly RemoteAppearanceTheme[] = ["light", "dark", "system"];

/** A6：预览看板固定展示 Claude 与 ZCode 两张静态卡（真实昼夜品牌色）。 */
const PREVIEW_TOOLS = ["claude", "zcode"] as const;
type PreviewTool = (typeof PREVIEW_TOOLS)[number];

function previewCardLabel(tool: PreviewTool): string {
  return i18n.t(
    tool === "claude"
      ? "mobile.remoteSettings.previewCardClaude"
      : "mobile.remoteSettings.previewCardZcode"
  );
}

function previewCardTitle(tool: PreviewTool): string {
  return i18n.t(
    tool === "claude"
      ? "mobile.remoteSettings.previewCardClaudeTitle"
      : "mobile.remoteSettings.previewCardZcodeTitle"
  );
}

/** 品牌点缀四式（edge / top / tint / none）——与正式看板卡同规则，
 *  颜色统一取注入的 --card-accent。 */
function previewCardStyle(accent: UiAccent, brand: string): CSSProperties {
  const style: CSSProperties & Record<string, string> = { "--card-accent": brand };
  if (accent === "edge") {
    style.borderInlineStart = "3px solid var(--card-accent)";
  } else if (accent === "top") {
    style.borderTop = "3px solid var(--card-accent)";
  } else if (accent === "tint") {
    // 与正式 Board 未选中 tint 卡精确一致：边框 28% 品牌色混 --cb，底色 7% 混 --cbg。
    style.borderColor = "color-mix(in srgb, var(--card-accent) 28%, var(--cb))";
    style.background = "color-mix(in srgb, var(--card-accent) 7%, var(--cbg))";
  }
  return style;
}

function skinName(key: string): string {
  return i18n.t(`settings.remoteAppearance.skin_${key}`);
}

function Section({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section className="remote-settings-section">
      <h2 className="text-sm font-semibold text-[var(--tx)]">{title}</h2>
      <div className="mt-2">{children}</div>
    </section>
  );
}

function ChoiceGroup<T extends string | number>(props: {
  label: string;
  values: readonly T[];
  selected: T;
  labelFor: (value: T) => string;
  testId: (value: T) => string;
  onSelect: (value: T) => void;
}) {
  return (
    <div className="remote-settings-choice-row">
      <span className="text-sm font-medium text-[var(--tx)]">{props.label}</span>
      <div role="group" aria-label={props.label} className="flex flex-wrap gap-1">
        {props.values.map((value) => (
          <button
            key={String(value)}
            type="button"
            data-testid={props.testId(value)}
            aria-pressed={props.selected === value}
            onClick={() => props.onSelect(value)}
            className="ui-choice-flat"
          >
            {props.labelFor(value)}
          </button>
        ))}
      </div>
    </div>
  );
}

function LivePreview({
  draft,
  reading,
}: {
  draft: RemoteAppearanceSnapshot;
  reading: MessageReadingPreferences;
}) {
  // 预览各有一条静态样例，两个频率下它们都是各自末条。
  const previewActions = (side: "user" | "assistant", copyText: string) => (
    <MessageActionRow
      side={side}
      copyText={copyText}
      timestampMs={new Date(2026, 9, 1, 10, side === "user" ? 15 : 16).getTime()}
      showTime={reading.messageTime === "both" || reading.messageTime === side}
      showRole={reading.showMessageRole}
      label={i18n.t("mobile.msgRender.copy")}
    />
  );
  const mode = resolveRemoteTheme(draft);
  const readScale = fontScaleFromTextSize(draft.textSize);
  return (
    <section aria-labelledby="remote-preview-title" className="mt-5">
      <div className="mb-2 flex items-center justify-between gap-2">
        <h2 id="remote-preview-title" className="text-sm font-semibold">
          {i18n.t("mobile.remoteSettings.previewTitle")}
        </h2>
        <span className="text-[11px] text-[var(--mut)]">
          {i18n.t("mobile.remoteSettings.previewSample")}
        </span>
      </div>
      <div data-testid="remote-settings-preview" className="remote-settings-preview">
        <div className="remote-settings-preview-bar">
          <LayoutGrid size={14} aria-hidden="true" />
          {i18n.t("mobile.remoteSettings.previewWorkspace")}
        </div>
        <div className="remote-settings-preview-panes">
          <article
            aria-label={i18n.t("mobile.remoteSettings.previewBoard")}
            className="remote-preview-board"
          >
            <h3>{i18n.t("mobile.remoteSettings.previewBoard")}</h3>
            {PREVIEW_TOOLS.map((tool) => {
              const brand =
                mode === "dark" ? TOOL_BRAND_COLORS_DARK[tool] : TOOL_BRAND_COLORS[tool];
              return (
                <div
                  key={tool}
                  data-testid={`preview-card-${tool}`}
                  data-tool={tool}
                  className="remote-preview-card"
                  style={previewCardStyle(draft.accent, brand)}
                >
                  <span className="remote-preview-card-tool">
                    <span aria-hidden="true" className="remote-preview-card-badge" />
                    {previewCardLabel(tool)}
                  </span>
                  <strong>{previewCardTitle(tool)}</strong>
                  <span className="text-[10px] text-[var(--mut)]">
                    {i18n.t("mobile.remoteSettings.previewCardMeta")}
                  </span>
                </div>
              );
            })}
          </article>
          <article
            aria-label={i18n.t("mobile.remoteSettings.previewConversation")}
            className="remote-preview-conversation"
          >
            <h3>{i18n.t("mobile.remoteSettings.previewConversation")}</h3>
            <div className="remote-preview-conversation-body" data-font-scale={readScale}>
              <p
                data-testid="preview-user-message"
                className="remote-preview-user bg-[var(--user-bubble-bg)] text-sm"
              >
                {i18n.t("mobile.remoteSettings.previewQuestion")}
              </p>
              {previewActions("user", i18n.t("mobile.remoteSettings.previewQuestion"))}
              <details data-testid="preview-tool" className="remote-preview-tool" open>
                <summary data-testid="preview-tool-summary" className="fold-row-minimal">
                  <ChevronRight size={13} aria-hidden="true" className="remote-preview-chevron" />
                  <span className="truncate">{i18n.t("mobile.remoteSettings.previewTool")}</span>
                </summary>
                <div className="fold-body-minimal">
                  <pre data-testid="preview-tool-args">{`{
  "path": "docs/workspace.md"
}`}</pre>
                </div>
              </details>
              <p data-testid="preview-assistant-text" className="text-sm">
                {i18n.t("mobile.remoteSettings.previewAnswer")}
              </p>
              {previewActions("assistant", i18n.t("mobile.remoteSettings.previewAnswer"))}
            </div>
            <div data-testid="preview-composer" className="remote-preview-composer">
              <span>{i18n.t("mobile.remoteSettings.previewInput")}</span>
              <span className="remote-preview-send" aria-hidden="true">
                <Send size={12} />
                {i18n.t("mobile.remoteSettings.previewSend")}
              </span>
            </div>
          </article>
          <article
            aria-label={i18n.t("mobile.remoteSettings.previewFile")}
            className="remote-preview-file"
          >
            <h3>
              <FileText size={13} aria-hidden="true" />
              {i18n.t("mobile.remoteSettings.previewFile")}
            </h3>
            <div
              data-testid="preview-file-content"
              data-font-scale={readScale}
              className="remote-preview-file-content md-body text-sm"
            >
              <ReactMarkdown remarkPlugins={[remarkGfm]}>
                {i18n.t("mobile.remoteSettings.previewMarkdownSample")}
              </ReactMarkdown>
            </div>
          </article>
        </div>
      </div>
    </section>
  );
}

export default function RemoteSettings({ onBack }: { onBack: () => void }) {
  const backRef = useRef<HTMLButtonElement>(null);
  useEffect(() => backRef.current?.focus(), []);
  // 已挂载时切换界面语言：本页文案全部走 i18n.t，但 i18n 换语言不会触发 React
  // 重渲染，这里显式订阅 languageChanged，让预览样例与全部文案即时更新。
  const [, bumpLanguage] = useReducer((n: number) => n + 1, 0);
  useEffect(() => {
    const onChange = () => bumpLanguage();
    i18n.on("languageChanged", onChange);
    return () => {
      i18n.off("languageChanged", onChange);
    };
  }, []);
  const appearance = useSyncExternalStore(
    subscribeRemoteAppearance,
    currentRemoteAppearanceState,
    currentRemoteAppearanceState
  );
  const preferences = useSyncExternalStore(
    subscribeRemotePreferences,
    currentRemotePreferences,
    currentRemotePreferences
  );
  const draft = appearance.draft;
  const mode = resolveRemoteTheme(draft);
  const dirty = remoteAppearanceIsDirty();
  const hostId = currentConfirmedHostId();
  const saving = appearance.saveState === "saving";
  const [rechecking, setRechecking] = useState(false);
  const recheckControllerRef = useRef<AbortController | null>(null);

  useEffect(() => {
    return () => {
      recheckControllerRef.current?.abort();
      recheckControllerRef.current = null;
    };
  }, []);

  const save = async () => {
    const ticket = beginRemoteAppearanceSave();
    if (ticket === null) return;
    try {
      const response = await saveUiConfig(ticket.snapshot, hostId, undefined, {
        baseKnown: ticket.baseKnown,
        editedFields: ticket.editedFields,
      });
      finishRemoteAppearanceSave(ticket, "saved", response);
    } catch (error) {
      const rejected =
        error instanceof ApiError && [400, 403, 409, 413, 422].includes(error.status ?? 0);
      finishRemoteAppearanceSave(ticket, rejected ? "error" : "unknown");
    }
  };

  const recheckHost = async () => {
    if (rechecking || !hostId) return;
    const expectedScope = currentRemoteAppearanceScope();
    const expectedMutationVersion = currentRemoteAppearanceMutationVersion();
    const expectedHost = hostId;
    const controller = new AbortController();
    recheckControllerRef.current?.abort();
    recheckControllerRef.current = controller;
    setRechecking(true);
    try {
      const response = await fetchUiConfig(controller.signal);
      if (!controller.signal.aborted && response && response.hostId === expectedHost) {
        const { hostId: _hostId, ...snapshot } = response;
        reconcileRemoteAppearanceFromHost(snapshot, expectedScope, expectedMutationVersion);
      }
    } catch {
      // 只读核对失败时保持 unknown 与当前草稿，不自动重投。
    } finally {
      if (recheckControllerRef.current === controller) {
        recheckControllerRef.current = null;
        setRechecking(false);
      }
    }
  };

  const statusKey =
    appearance.saveState === "saving"
      ? "saveSaving"
      : appearance.saveState === "error"
        ? "saveFailed"
        : appearance.saveState === "unknown"
          ? "saveUnknown"
          : dirty
            ? "saveDirty"
            : appearance.saveState === "saved"
              ? "saveSaved"
              : "saveIdle";

  return (
    <div
      data-testid="remote-settings-page"
      role="dialog"
      aria-modal="true"
      aria-label={i18n.t("mobile.remoteSettings.title")}
      className="fixed inset-0 z-[80] overflow-y-auto overscroll-contain bg-[var(--pg)] [font-family:var(--font-ui)] text-[var(--tx)]"
    >
      <div className="mx-auto min-h-full w-full max-w-[76rem] px-4 pt-3 pb-8">
        <button
          ref={backRef}
          type="button"
          data-testid="remote-settings-back"
          onClick={onBack}
          className="ui-button"
        >
          <ArrowLeft size={14} aria-hidden="true" />
          {i18n.t("mobile.remoteSettings.back")}
        </button>
        <h1 className="mt-3 text-xl font-bold tracking-tight">
          {i18n.t("mobile.remoteSettings.title")}
        </h1>
        <p className="mt-1 text-xs text-[var(--mut)]">{i18n.t("mobile.remoteSettings.intro")}</p>

        <Section title={i18n.t("mobile.remoteSettings.basicTitle")}>
          <div className="remote-settings-basic-grid">
            <ChoiceGroup
              label={i18n.t("mobile.remoteSettings.uiScale")}
              values={REMOTE_UI_SCALES}
              selected={draft.uiScale}
              labelFor={(value: RemoteUiScale) =>
                i18n.t("mobile.remoteSettings.uiScaleOption", { percent: value })
              }
              testId={(value) => `ui-scale-option-${value}`}
              onSelect={(uiScale) => updateRemoteAppearance({ uiScale })}
            />
            <div className="remote-settings-toggle-row">
              <div>
                <span className="block text-sm font-medium">
                  {i18n.t("mobile.remoteSettings.sound")}
                </span>
                <span className="mt-1 block text-[11px] text-[var(--mut)]">
                  {i18n.t("mobile.remoteSettings.soundDetail")}
                </span>
              </div>
              <button
                type="button"
                role="switch"
                aria-label={i18n.t("mobile.remoteSettings.sound")}
                aria-checked={preferences.sound}
                data-testid="sound-pref-toggle"
                onClick={() => updateRemotePreferences({ sound: !preferences.sound })}
                className="ui-switch"
              >
                <span className="ui-switch-track" aria-hidden="true">
                  <span className="ui-switch-knob" />
                </span>
              </button>
            </div>
            <div className="remote-settings-toggle-row">
              <div>
                <span className="block text-sm font-medium">
                  {i18n.t("mobile.remoteSettings.attachments")}
                </span>
                <span className="mt-1 block text-[11px] text-[var(--mut)]">
                  {i18n.t("mobile.composer.attachHint")}
                </span>
              </div>
              <button
                type="button"
                role="switch"
                aria-label={i18n.t("mobile.remoteSettings.attachments")}
                aria-checked={preferences.attachmentEntry}
                data-testid="attachment-pref-toggle"
                onClick={() =>
                  updateRemotePreferences({ attachmentEntry: !preferences.attachmentEntry })
                }
                className="ui-switch"
              >
                <span className="ui-switch-track" aria-hidden="true">
                  <span className="ui-switch-knob" />
                </span>
              </button>
            </div>
          </div>
        </Section>

        <Section title={i18n.t("mobile.remoteSettings.readingTitle")}>
          <div className="remote-settings-basic-grid">
            <ChoiceGroup
              label={i18n.t("mobile.remoteSettings.messageTime")}
              values={MESSAGE_TIMES}
              selected={preferences.messageTime}
              labelFor={(value) => i18n.t(`mobile.remoteSettings.messageTimes.${value}`)}
              testId={(value) => `message-time-${value}`}
              onSelect={(messageTime) => updateRemotePreferences({ messageTime })}
            />
            <ChoiceGroup
              label={i18n.t("mobile.remoteSettings.messageTimeRange")}
              values={MESSAGE_TIME_RANGES}
              selected={preferences.messageTimeRange}
              labelFor={(value) => i18n.t(`mobile.remoteSettings.messageTimeRanges.${value}`)}
              testId={(value) => `message-range-${value}`}
              onSelect={(messageTimeRange) => updateRemotePreferences({ messageTimeRange })}
            />
            <div className="remote-settings-toggle-row">
              <span className="text-sm font-medium">
                {i18n.t("mobile.remoteSettings.showMessageRole")}
              </span>
              <button
                type="button"
                role="switch"
                aria-label={i18n.t("mobile.remoteSettings.showMessageRole")}
                aria-checked={preferences.showMessageRole}
                data-testid="message-role-toggle"
                onClick={() =>
                  updateRemotePreferences({ showMessageRole: !preferences.showMessageRole })
                }
                className="ui-switch"
              >
                <span className="ui-switch-track" aria-hidden="true">
                  <span className="ui-switch-knob" />
                </span>
              </button>
            </div>
          </div>
          <p className="mt-1 text-xs text-[var(--mut)]">
            {i18n.t("mobile.remoteSettings.readingScope")}
          </p>
        </Section>

        <Section title={i18n.t("mobile.remoteSettings.appearanceTitle")}>
          <div className="remote-settings-appearance-grid">
            <ChoiceGroup
              label={i18n.t("mobile.remoteSettings.theme")}
              values={THEMES}
              selected={draft.theme}
              labelFor={(value) =>
                i18n.t(
                  `mobile.remoteSettings.theme${value === "light" ? "Light" : value === "dark" ? "Dark" : "System"}`
                )
              }
              testId={(value) => `theme-option-${value}`}
              onSelect={(theme) => updateRemoteAppearance({ theme })}
            />
            <ChoiceGroup
              label={i18n.t("mobile.remoteSettings.font")}
              values={REMOTE_TEXT_SIZES}
              selected={draft.textSize}
              labelFor={(value: RemoteTextSize) =>
                i18n.t(`mobile.remoteSettings.textSizeOptions.${value}`)
              }
              testId={(value) => `text-size-option-${value}`}
              onSelect={(textSize) => updateRemoteAppearance({ textSize })}
            />
          </div>
          <h3 className="remote-settings-skin-title">
            {i18n.t("mobile.remoteSettings.hostTitle")}
          </h3>
          <p className="mt-1 text-[11px] text-[var(--mut)]">
            {i18n.t("mobile.remoteSettings.hostIntro")}
          </p>
          <ChoiceGroup
            label={i18n.t(
              mode === "dark"
                ? "mobile.remoteSettings.skinNightLabel"
                : "mobile.remoteSettings.skinDayLabel"
            )}
            values={mode === "dark" ? NIGHT_SKINS : DAY_SKINS}
            selected={mode === "dark" ? draft.nightSkin : draft.daySkin}
            labelFor={skinName}
            testId={(value) => `${mode === "dark" ? "night" : "day"}-skin-option-${value}`}
            onSelect={(skin) => {
              if (mode === "dark") {
                updateRemoteAppearance({ nightSkin: skin as (typeof NIGHT_SKINS)[number] });
              } else {
                updateRemoteAppearance({ daySkin: skin as (typeof DAY_SKINS)[number] });
              }
            }}
          />
          <ChoiceGroup
            label={i18n.t("mobile.remoteSettings.skinFontLabel")}
            values={UI_FONTS}
            selected={draft.font}
            labelFor={(value) => i18n.t(`settings.remoteAppearance.${FONT_NAME_KEYS[value]}`)}
            testId={(value) => `skin-font-option-${value}`}
            onSelect={(font) => updateRemoteAppearance({ font })}
          />
          <ChoiceGroup
            label={i18n.t("mobile.remoteSettings.skinRadiusLabel")}
            values={UI_RADII}
            selected={draft.radius}
            labelFor={(value) => i18n.t(`settings.remoteAppearance.r_${value}`)}
            testId={(value) => `skin-radius-option-${value}`}
            onSelect={(radius) => updateRemoteAppearance({ radius })}
          />
          <ChoiceGroup
            label={i18n.t("mobile.remoteSettings.skinAccentLabel")}
            values={UI_ACCENTS}
            selected={draft.accent}
            labelFor={(value) => i18n.t(`settings.remoteAppearance.${ACCENT_NAME_KEYS[value]}`)}
            testId={(value) => `skin-accent-option-${value}`}
            onSelect={(accent) => updateRemoteAppearance({ accent })}
          />
        </Section>

        <LivePreview draft={draft} reading={preferences} />

        <section
          data-testid="appearance-save-bar"
          data-state={appearance.saveState}
          className="remote-settings-save-bar"
          aria-label={i18n.t("mobile.remoteSettings.saveAria")}
        >
          <div role="status" aria-live="polite">
            <strong data-testid="appearance-save-status" className="block text-sm">
              {i18n.t(`mobile.remoteSettings.${statusKey}`)}
            </strong>
            <span className="mt-0.5 block text-[11px] text-[var(--mut)]">
              {i18n.t(
                hostId
                  ? "mobile.remoteSettings.saveHostNote"
                  : "mobile.remoteSettings.saveHostUnavailable"
              )}
            </span>
          </div>
          <div className="flex items-center gap-2">
            {appearance.saveState === "unknown" && (
              <button
                type="button"
                data-testid="appearance-recheck"
                disabled={rechecking || !hostId}
                onClick={() => void recheckHost()}
                className="ui-button min-w-24"
              >
                {i18n.t(
                  rechecking ? "mobile.remoteSettings.rechecking" : "mobile.remoteSettings.recheck"
                )}
              </button>
            )}
            <button
              type="button"
              data-testid="appearance-save"
              disabled={!dirty || saving || appearance.saveState === "unknown" || !hostId}
              onClick={() => void save()}
              className="ui-button ui-button--primary min-w-24"
            >
              {i18n.t("mobile.remoteSettings.save")}
            </button>
          </div>
        </section>
      </div>
    </div>
  );
}
