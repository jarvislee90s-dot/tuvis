// T07：远程设置页（工作区内的独立页面层）。
//
// 规格依据 spec §3.3 / §11.1（UI-1 起以 §11.1 为准）：网页／PWA 是远程皮肤唯一
// 可编辑入口。卡片分两组，标题旁明示写入范围：
// - 外观与阅读 = 仅此浏览器（主题/正文字号/界面大小/提示音，本地偏好记录）；
// - 远程端皮肤 = 本页设置（四组皮肤控件，写按配对主机隔离的用户层）。
//
// 所有权边界：本页任何操作都不调用 Tauri invoke / 网络接口，不写桌面
// remote_ui_config；皮肤只写 theme.ts 的用户层（不广播、不跨页同步），
// 其它偏好只写 remote-preferences 中按配对主机隔离的记录。
import { useEffect, useRef, useSyncExternalStore, type ReactNode } from "react";
import { ArrowLeft, Check } from "lucide-react";
import i18n from "@/i18n";
import {
  REMOTE_TEXT_SIZES,
  REMOTE_UI_SCALES,
  currentRemotePreferences,
  subscribeRemotePreferences,
  updateRemotePreferences,
  type RemoteTheme,
} from "./remote-preferences";
import { SKIN_SWATCHES } from "./skin-swatches";
import {
  ACCENT_NAME_KEYS,
  DAY_SKINS,
  DEFAULT_UI_CONFIG,
  FONT_NAME_KEYS,
  NIGHT_SKINS,
  UI_ACCENTS,
  UI_FONTS,
  UI_RADII,
  applyTheme,
  applyUserUiConfig,
  clearUserUiConfig,
  currentUiConfig,
  currentUiConfigClearFailed,
  currentUiConfigIsUserSet,
  currentUiConfigRevision,
  currentUiConfigSaveFailed,
  currentUiConfigSource,
  subscribeUiConfig,
  type UiConfigSource,
} from "./theme";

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
  const userSet = currentUiConfigIsUserSet();
  const clearPending = currentUiConfigClearFailed();
  const saveFailed = currentUiConfigSaveFailed();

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

  /** 皮肤组：复用 ui-tab，不另造样式体系；触屏 44px 由 ui-tab 全局媒体查询承担。
   *  窄屏（390 及以下）标签在上、选项组占满剩余宽度并可换行——四字标签
   *  （如「品牌点缀」）不得被右侧控件挤成竖排。 */
  const skinGroup = <T extends string | number>(
    labelKey: string,
    options: readonly T[],
    selected: T,
    optionLabel: (value: T) => string,
    testId: (value: T) => string,
    onSelect: (value: T) => void
  ) => (
    <div className="flex flex-col gap-1.5 border-b border-[var(--stroke)] py-2.5 last:border-b-0">
      <span className="block text-sm font-medium text-[var(--tx)]">
        {i18n.t(`mobile.remoteSettings.${labelKey}`)}
      </span>
      <div
        role="group"
        aria-label={i18n.t(`mobile.remoteSettings.${labelKey}`)}
        className="flex flex-wrap gap-0.5 self-start rounded-lg border border-[var(--control-edge)] bg-[var(--control-fill)] p-0.5"
      >
        {options.map((value) => (
          <button
            key={String(value)}
            type="button"
            data-testid={testId(value)}
            aria-pressed={selected === value}
            onClick={() => onSelect(value)}
            className="ui-tab"
          >
            {optionLabel(value)}
          </button>
        ))}
      </div>
    </div>
  );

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
        <p className="mt-1 text-xs text-[var(--mut)]">
          {i18n.t("mobile.remoteSettings.skinScope")} ·{" "}
          {i18n.t("mobile.remoteSettings.appearanceScope")}
        </p>

        {/* ① 仅此浏览器：日夜 / 内容字号 / 提示音（写入本地偏好记录） */}
        <Card
          title={i18n.t("mobile.remoteSettings.appearanceTitle")}
          scope={i18n.t("mobile.remoteSettings.appearanceScope")}
        >
          <Row
            title={i18n.t("mobile.remoteSettings.theme")}
            detail={`${i18n.t("mobile.remoteSettings.skinScope")} · ${i18n.t(
              "mobile.remoteSettings.skinDayLabel"
            )} / ${i18n.t("mobile.remoteSettings.skinNightLabel")}`}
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
          {/* UI-2（2026-12-02）：正文字号用四档语义名（小／较小／标准／大），
              只作用于阅读正文与行高；操作文字、图标与栏宽由下方「界面大小」管。 */}
          <Row
            title={i18n.t("mobile.remoteSettings.font")}
            detail={i18n.t("mobile.remoteSettings.fontDetail")}
          >
            <div
              role="group"
              aria-label={i18n.t("mobile.remoteSettings.font")}
              className="inline-flex rounded-lg border border-[var(--control-edge)] bg-[var(--control-fill)] p-0.5"
            >
              {REMOTE_TEXT_SIZES.map((size) => (
                <button
                  key={size}
                  type="button"
                  data-testid={`text-size-option-${size}`}
                  aria-pressed={preferences.textSize === size}
                  onClick={() => updateRemotePreferences({ textSize: size })}
                  className="ui-tab"
                >
                  {i18n.t(`mobile.remoteSettings.textSizeOptions.${size}`)}
                </button>
              ))}
            </div>
          </Row>
          {/* UI-2：界面大小（百分比）与正文字号是两套独立设置：只缩放操作文字、
              图标、间距与控件外壳，不改变阅读字号，也不会二次乘正文倍率。 */}
          <Row
            title={i18n.t("mobile.remoteSettings.uiScale")}
            detail={i18n.t("mobile.remoteSettings.uiScaleDetail")}
          >
            <div
              role="group"
              aria-label={i18n.t("mobile.remoteSettings.uiScale")}
              className="inline-flex rounded-lg border border-[var(--control-edge)] bg-[var(--control-fill)] p-0.5"
            >
              {REMOTE_UI_SCALES.map((scale) => (
                <button
                  key={scale}
                  type="button"
                  data-testid={`ui-scale-option-${scale}`}
                  aria-pressed={preferences.uiScale === scale}
                  onClick={() => updateRemotePreferences({ uiScale: scale })}
                  className="ui-tab"
                >
                  {i18n.t("mobile.remoteSettings.uiScaleOption", { percent: scale })}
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

        {/* ② 远程端皮肤：网页/PWA 是唯一编辑入口（spec §11.1）。四组控件写
            theme.ts 的用户层（按配对主机隔离、只作用于本页），不发广播、不写宿主。 */}
        <Card
          title={i18n.t("mobile.remoteSettings.hostTitle")}
          scope={i18n.t("mobile.remoteSettings.skinScope")}
        >
          {/* 保存失败提示放在皮肤卡首行（预览旁）：900px 高视口打开设置即见，
              无需滚动到卡片底部；按字段追踪，全部落盘后才消失。 */}
          {saveFailed && (
            <p
              data-testid="skin-save-failed"
              role="alert"
              className="status-warn mt-1.5 text-[11px]"
            >
              {i18n.t("mobile.remoteSettings.skinSaveFailed")}
            </p>
          )}
          <p className="mt-1.5 text-[12px] text-[var(--mut)]">
            {i18n.t("mobile.remoteSettings.hostIntro")}
          </p>

          <div className="mt-2 grid grid-cols-2 gap-2">
            {skinSample("day")}
            {skinSample("night")}
          </div>

          {skinGroup(
            "skinDayLabel",
            DAY_SKINS,
            config.daySkin as (typeof DAY_SKINS)[number],
            (key) => skinName(key),
            (key) => `day-skin-option-${key}`,
            (key) => applyUserUiConfig({ daySkin: key })
          )}
          {skinGroup(
            "skinNightLabel",
            NIGHT_SKINS,
            config.nightSkin as (typeof NIGHT_SKINS)[number],
            (key) => skinName(key),
            (key) => `night-skin-option-${key}`,
            (key) => applyUserUiConfig({ nightSkin: key })
          )}
          {skinGroup(
            "skinFontLabel",
            UI_FONTS,
            config.font as (typeof UI_FONTS)[number],
            (key) => i18n.t(`settings.remoteAppearance.${FONT_NAME_KEYS[key] ?? "fontStd"}`),
            (key) => `skin-font-option-${key}`,
            (key) => applyUserUiConfig({ font: key })
          )}
          {skinGroup(
            "skinRadiusLabel",
            UI_RADII,
            config.radius as (typeof UI_RADII)[number],
            (value) => i18n.t(`settings.remoteAppearance.r_${value}`),
            (value) => `skin-radius-option-${value}`,
            (value) => applyUserUiConfig({ radius: value })
          )}
          {skinGroup(
            "skinAccentLabel",
            UI_ACCENTS,
            config.accent as (typeof UI_ACCENTS)[number],
            (key) => i18n.t(`settings.remoteAppearance.${ACCENT_NAME_KEYS[key] ?? "a_edge"}`),
            (key) => `skin-accent-option-${key}`,
            (key) => applyUserUiConfig({ accent: key })
          )}

          <p data-testid="host-appearance-summary" className="mt-2 text-xs text-[var(--tx)]">
            {summary}
          </p>
          <div className="mt-1 flex flex-wrap items-center gap-2">
            <p
              data-testid="host-appearance-source"
              role="status"
              className="text-[11px] text-[var(--mut)]"
            >
              {i18n.t("mobile.remoteSettings.hostSource", {
                source: i18n.t(`mobile.remoteSettings.${SOURCE_KEYS[source]}`),
              })}
            </p>
            {userSet && (
              <span
                data-testid="skin-user-set"
                className="rounded-md border border-[var(--control-edge)] bg-[var(--control-fill)] px-1.5 py-0.5 text-[11px] text-[var(--accent-label)]"
              >
                {i18n.t("mobile.remoteSettings.skinUserSet")}
              </span>
            )}
            {(userSet || clearPending) && (
              <button
                type="button"
                data-testid="skin-restore-host"
                data-clear-pending={clearPending ? "true" : "false"}
                onClick={() => clearUserUiConfig()}
                className="ui-button"
              >
                {i18n.t("mobile.remoteSettings.skinRestoreHost")}
              </button>
            )}
          </div>
          <p className="mt-1 text-[11px] text-[var(--mut)]">
            {i18n.t("mobile.remoteSettings.skinLocalNote")}
          </p>
        </Card>
      </div>
    </div>
  );
}
