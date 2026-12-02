// T07：远程设置页（工作区内的独立页面层）。
//
// 规格依据 spec §3.3 / §11：手机设置用单列卡片；先放常用的日夜、内容字号与提示音，
// 次级区只读展示桌面下发的皮肤摘要。两组标题旁明示写入范围：
// - 外观与阅读 = 仅此浏览器（本地偏好记录）；
// - 远程端皮肤 = 桌面下发（只读摘要，无「保存并下发」）。
//
// 所有权边界：本页任何操作都不调用 Tauri invoke / 网络接口，不写桌面
// remote_ui_config；只写 remote-preferences 中按配对 origin 隔离的记录。
import { useEffect, useRef, useSyncExternalStore, type ReactNode } from "react";
import { ArrowLeft, Check } from "lucide-react";
import i18n from "@/i18n";
import {
  REMOTE_FONT_SCALES,
  currentRemotePreferences,
  subscribeRemotePreferences,
  updateRemotePreferences,
  type RemoteTheme,
} from "./remote-preferences";
import { SKIN_SWATCHES } from "./skin-swatches";
import {
  applyTheme,
  currentUiConfig,
  currentUiConfigRevision,
  currentUiConfigSource,
  subscribeUiConfig,
  type UiConfig,
  type UiConfigSource,
} from "./theme";

/** 无下发配置时的展示回退 = mobile.css 默认纸感对 / 标准 / 12px / 左侧彩檐 */
const DEFAULT_UI_CONFIG: UiConfig = {
  daySkin: "lpaper",
  nightSkin: "npaper",
  font: "std",
  radius: 12,
  accent: "edge",
};

const FONT_NAME_KEYS: Record<string, string> = {
  std: "fontStd",
  term: "fontTerm",
  round: "fontRound",
  serif: "fontSerif",
};

const ACCENT_NAME_KEYS: Record<string, string> = {
  edge: "a_edge",
  top: "a_top",
  tint: "a_tint",
  none: "a_none",
};

const SOURCE_KEYS: Record<UiConfigSource, string> = {
  host: "sourceHost",
  mirror: "sourceMirror",
  default: "sourceDefault",
};

const THEMES: readonly RemoteTheme[] = ["light", "dark"];

function skinName(key: string): string {
  // 复用桌面配置器的皮肤命名键：两端同名同义（spec §11.1）
  return i18n.t(`settings.remoteAppearance.skin_${key}`);
}

function Card(props: { title: string; scope: string; children: ReactNode }) {
  return (
    <section className="mt-3 rounded-xl border border-[var(--stroke)] bg-[var(--cbg)] px-3.5 py-3">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h2 className="text-sm font-semibold text-[var(--tx)]">{props.title}</h2>
        <span className="rounded-md border border-[var(--control-edge)] bg-[var(--control-fill)] px-1.5 py-0.5 text-[11px] text-[var(--accent-label)]">
          {props.scope}
        </span>
      </div>
      {props.children}
    </section>
  );
}

function Row(props: { title: string; detail?: string; children: ReactNode }) {
  return (
    <div className="flex min-h-14 items-center justify-between gap-3 border-b border-[var(--stroke)] py-2.5 last:border-b-0">
      <div className="min-w-0">
        <span className="block text-sm font-medium text-[var(--tx)]">{props.title}</span>
        {props.detail != null && (
          <span className="mt-0.5 block text-[11px] text-[var(--mut)]">{props.detail}</span>
        )}
      </div>
      <div className="shrink-0">{props.children}</div>
    </div>
  );
}

export default function RemoteSettings({ onBack }: { onBack: () => void }) {
  const backRef = useRef<HTMLButtonElement>(null);
  // 打开即把焦点移入页面层（aria-modal 的前提）；关闭后的焦点归还由 App 负责
  useEffect(() => {
    backRef.current?.focus();
  }, []);

  const preferences = useSyncExternalStore(
    subscribeRemotePreferences,
    currentRemotePreferences,
    currentRemotePreferences
  );
  // UiConfig 晚到（/ui-config 异步响应）时摘要/来源即时刷新，无需重开设置
  useSyncExternalStore(subscribeUiConfig, currentUiConfigRevision, currentUiConfigRevision);
  const config = currentUiConfig() ?? DEFAULT_UI_CONFIG;
  const source = currentUiConfigSource();

  const daySwatch =
    SKIN_SWATCHES[config.daySkin as keyof typeof SKIN_SWATCHES] ?? SKIN_SWATCHES.lpaper;
  const nightSwatch =
    SKIN_SWATCHES[config.nightSkin as keyof typeof SKIN_SWATCHES] ?? SKIN_SWATCHES.npaper;
  const fontNameKey = FONT_NAME_KEYS[config.font] ?? "fontStd";
  const accentNameKey = ACCENT_NAME_KEYS[config.accent] ?? "a_edge";
  const fontName = i18n.t(`settings.remoteAppearance.${fontNameKey}`);
  const accentName = i18n.t(`settings.remoteAppearance.${accentNameKey}`);
  const summary = i18n.t("mobile.remoteSettings.hostSummary", {
    font: fontName,
    radius: config.radius,
    accent: accentName,
  });

  const skinSample = (mode: "day" | "night") => {
    const key = mode === "day" ? config.daySkin : config.nightSkin;
    const swatch = mode === "day" ? daySwatch : nightSwatch;
    return (
      <div
        data-testid={`skin-sample-${mode}`}
        data-skin-key={key}
        data-pg={swatch.pg}
        className="min-w-0 overflow-hidden rounded-lg border border-[var(--stroke)]"
      >
        <span className="block px-1.5 py-1 text-[11px] text-[var(--mut)]">
          {i18n.t(
            mode === "day" ? "mobile.remoteSettings.skinDay" : "mobile.remoteSettings.skinNight",
            { name: skinName(key) }
          )}
        </span>
        <div className="p-1.5 text-[10px]" style={{ background: swatch.pg, color: swatch.tx }}>
          <span
            className="block rounded border px-1.5 py-1"
            style={{ background: swatch.cbg, borderColor: swatch.cb }}
          >
            {i18n.t("mobile.remoteSettings.sampleText")}
          </span>
        </div>
      </div>
    );
  };

  return (
    <div
      data-testid="remote-settings-page"
      role="dialog"
      aria-modal="true"
      aria-label={i18n.t("mobile.remoteSettings.title")}
      className="fixed inset-0 z-[80] overflow-y-auto overscroll-contain bg-[var(--pg)] [font-family:var(--font-ui)] text-[var(--tx)]"
    >
      <div className="mx-auto flex min-h-full w-full max-w-[43rem] flex-col px-4 pt-3 pb-8">
        <button
          ref={backRef}
          type="button"
          data-testid="remote-settings-back"
          onClick={onBack}
          className="ui-button self-start"
        >
          <ArrowLeft size={14} aria-hidden="true" />
          {i18n.t("mobile.remoteSettings.back")}
        </button>
        <h1 className="mt-3 text-xl font-bold tracking-tight">
          {i18n.t("mobile.remoteSettings.title")}
        </h1>
        <p className="mt-1 text-xs text-[var(--mut)]">{i18n.t("mobile.remoteSettings.intro")}</p>

        {/* ① 仅此浏览器：日夜 / 内容字号 / 提示音（写入本地偏好记录） */}
        <Card
          title={i18n.t("mobile.remoteSettings.appearanceTitle")}
          scope={i18n.t("mobile.remoteSettings.appearanceScope")}
        >
          <Row
            title={i18n.t("mobile.remoteSettings.theme")}
            detail={i18n.t("mobile.remoteSettings.themeDetail")}
          >
            <div
              role="group"
              aria-label={i18n.t("mobile.remoteSettings.theme")}
              className="inline-flex rounded-lg border border-[var(--control-edge)] bg-[var(--control-fill)] p-0.5"
            >
              {THEMES.map((theme) => (
                <button
                  key={theme}
                  type="button"
                  data-testid={`theme-option-${theme}`}
                  aria-pressed={preferences.theme === theme}
                  onClick={() => applyTheme(theme)}
                  className="ui-tab"
                >
                  {i18n.t(
                    theme === "light"
                      ? "mobile.remoteSettings.themeLight"
                      : "mobile.remoteSettings.themeDark"
                  )}
                </button>
              ))}
            </div>
          </Row>
          <Row
            title={i18n.t("mobile.remoteSettings.font")}
            detail={i18n.t("mobile.remoteSettings.fontDetail")}
          >
            <div
              role="group"
              aria-label={i18n.t("mobile.remoteSettings.font")}
              className="inline-flex rounded-lg border border-[var(--control-edge)] bg-[var(--control-fill)] p-0.5"
            >
              {REMOTE_FONT_SCALES.map((scale) => (
                <button
                  key={scale}
                  type="button"
                  data-testid={`font-option-${scale}`}
                  aria-pressed={preferences.fontScale === scale}
                  onClick={() => updateRemotePreferences({ fontScale: scale })}
                  className="ui-tab"
                >
                  {i18n.t("mobile.remoteSettings.fontOption", {
                    percent: Math.round(scale * 100),
                  })}
                </button>
              ))}
            </div>
          </Row>
          <Row
            title={i18n.t("mobile.remoteSettings.sound")}
            detail={i18n.t("mobile.remoteSettings.soundDetail")}
          >
            <button
              type="button"
              data-testid="sound-pref-toggle"
              aria-pressed={preferences.sound}
              onClick={() => updateRemotePreferences({ sound: !preferences.sound })}
              className="ui-button"
            >
              {preferences.sound && <Check size={13} aria-hidden="true" />}
              {i18n.t(
                preferences.sound
                  ? "mobile.remoteSettings.soundOn"
                  : "mobile.remoteSettings.soundOff"
              )}
            </button>
          </Row>
          {/* C11：附件开关默认开启；原 Composer 的「?」知情说明整体搬到这里常显，
              只决定新附件入口，不删除已有附件/不改写原稿。 */}
          <Row
            title={i18n.t("mobile.remoteSettings.attachments")}
            detail={i18n.t("mobile.composer.attachHint")}
          >
            <button
              type="button"
              data-testid="attachment-pref-toggle"
              aria-pressed={preferences.attachmentEntry}
              onClick={() =>
                updateRemotePreferences({ attachmentEntry: !preferences.attachmentEntry })
              }
              className="ui-button"
            >
              {preferences.attachmentEntry && <Check size={13} aria-hidden="true" />}
              {i18n.t(
                preferences.attachmentEntry
                  ? "mobile.remoteSettings.attachmentsOn"
                  : "mobile.remoteSettings.attachmentsOff"
              )}
            </button>
          </Row>
        </Card>

        {/* ② 桌面下发：只读摘要（名称/色样/字体/圆角/点缀 + 来源） */}
        <Card
          title={i18n.t("mobile.remoteSettings.hostTitle")}
          scope={i18n.t("mobile.remoteSettings.hostScope")}
        >
          <p className="mt-1.5 text-[12px] text-[var(--mut)]">
            {i18n.t("mobile.remoteSettings.hostIntro")}
          </p>
          <div className="mt-2 grid grid-cols-2 gap-2">
            {skinSample("day")}
            {skinSample("night")}
          </div>
          <p data-testid="host-appearance-summary" className="mt-2 text-xs text-[var(--tx)]">
            {summary}
          </p>
          <p
            data-testid="host-appearance-source"
            role="status"
            className="mt-1 text-[11px] text-[var(--mut)]"
          >
            {i18n.t("mobile.remoteSettings.hostSource", {
              source: i18n.t(`mobile.remoteSettings.${SOURCE_KEYS[source]}`),
            })}
          </p>
          <p className="mt-1 text-[11px] text-[var(--mut)]">
            {i18n.t("mobile.remoteSettings.hostReadonly")}
          </p>
        </Card>
      </div>
    </div>
  );
}
