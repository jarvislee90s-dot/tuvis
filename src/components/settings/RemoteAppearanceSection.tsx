import { useTranslation } from "react-i18next";
import { SETTINGS_CARD_TITLE } from "@/components/settings/typography";

// 远程端外观（2026-10-05 UI 改版 → 2026-12-02 UI-1 收口）：
// spec §11.1 已定稿「网页／PWA 是远程皮肤唯一可编辑入口」。桌面此卡从
// 「编辑 + 保存并下发」降为指引卡：
// - 不再渲染任何皮肤编辑控件，也不再调用 get_setting/set_setting；
// - 旧的 settings KV（remote_ui_config）只作为网页首次初始化的可信初值，
//   由 /m/api/v1/ui-config 只读下发，桌面不再改写；
// - 桌面本机主题仍由「外观与皮肤」卡（pages/settings.tsx）管理，与本卡无关。
export default function RemoteAppearanceSection() {
  const { t } = useTranslation();

  return (
    <div className="overflow-hidden rounded-xl border">
      <div className="bg-muted/40 flex items-baseline gap-2 border-b px-4 py-2.5">
        <h2 className={SETTINGS_CARD_TITLE}>{t("settings.remoteAppearance.title")}</h2>
        <span className="text-muted-foreground text-xs">{t("settings.remoteAppearance.hint")}</span>
        <span className="ml-auto rounded-full bg-sky-600/10 px-2 py-0.5 text-[11px] font-medium text-sky-700 dark:text-sky-400">
          {t("settings.remoteAppearance.scope")}
        </span>
      </div>
      <div className="px-4 py-4">
        <p className="text-foreground text-sm font-medium">
          {t("settings.remoteAppearance.webOnlyTitle")}
        </p>
        <p className="text-muted-foreground mt-1.5 text-xs leading-relaxed">
          {t("settings.remoteAppearance.webOnlyBody")}
        </p>
      </div>
    </div>
  );
}
