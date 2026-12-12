// 工具「程序定位」小节（2026-12-08）：显示共用 locator 的解析结果与来源，
// 支持刷新、手选绝对路径、清除为自动。只做桌面选择——不做自由文本/远程输入。
//
// 数据契约（后端 commands/settings.rs::get_tool_program，serde camelCase）：
//   { toolId, resolved, source, launchEntry, binary, wrapper, version, explicitPath, error }
// version 为 null = 未知（探测失败/超时），禁止据此声称版本错配或未安装。
import { useCallback, useEffect, useState } from "react";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { getToolProgram, setToolProgram, type ToolProgramView } from "@/lib/api/settings";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { RotateCw } from "lucide-react";
import {
  SETTINGS_BADGE,
  SETTINGS_FIELD,
  SETTINGS_HINT,
  SETTINGS_NOTE,
} from "@/components/settings/typography";

export type { ToolProgramView } from "@/lib/api/settings";

const SOURCE_LABEL_KEY: Record<string, string> = {
  explicitSetting: "settings.tools.program.sourceExplicit",
  opencodeBinaryEnv: "settings.tools.program.sourceEnv",
  knownPath: "settings.tools.program.sourceKnown",
  path: "settings.tools.program.sourcePath",
};

export function ToolProgramSection({ toolId }: { toolId: string }) {
  const { t } = useTranslation();
  const [view, setView] = useState<ToolProgramView | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const refresh = useCallback(
    async (withVersion: boolean) => {
      setBusy(true);
      setError(null);
      try {
        setView(await getToolProgram(toolId, withVersion));
      } catch (e) {
        setError(String(e));
      } finally {
        setBusy(false);
      }
    },
    [toolId]
  );

  useEffect(() => {
    // 打开设置页只解析路径（不启动 CLI 子进程）；版本探测留给「刷新」按钮。
    void refresh(false);
  }, [refresh]);

  const choosePath = async () => {
    // 选择框本身也放进 busy/try：对话框调用可能拒绝（权限/平台不支持），
    // 且选择期间必须防重入（重复点击叠开多个选择器）。
    if (busy) return;
    setBusy(true);
    setError(null);
    try {
      const picked = (await openDialog({ multiple: false, directory: false })) as string | null;
      if (!picked) return;
      await setToolProgram(toolId, picked);
      await refresh(false);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const clearPath = async () => {
    setBusy(true);
    setError(null);
    try {
      await setToolProgram(toolId, null);
      await refresh(false);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  if (!view && !error) {
    return <p className={SETTINGS_HINT}>{t("settings.tools.program.loading")}</p>;
  }

  return (
    <div data-testid={`tool-program-${toolId}`} className="space-y-2">
      <div className="flex flex-wrap items-center gap-2">
        <span className={SETTINGS_FIELD}>{t("settings.tools.program.title")}</span>
        <span
          className={`rounded px-1.5 py-0.5 ${SETTINGS_BADGE} ${
            view?.resolved ? "bg-emerald-500/10 text-emerald-500" : "bg-amber-500/10 text-amber-600"
          }`}
        >
          {view?.resolved
            ? t("settings.tools.program.ready")
            : t("settings.tools.program.notResolved")}
        </span>
        <Button
          type="button"
          variant="ghost"
          size="sm"
          disabled={busy}
          onClick={() => void refresh(true)}
          aria-label={t("settings.tools.program.refresh")}
        >
          <RotateCw size={14} aria-hidden />
        </Button>
      </div>

      {view?.resolved && (
        <>
          <p className={SETTINGS_HINT}>
            {t("settings.tools.program.source")}：
            {SOURCE_LABEL_KEY[view.source ?? ""]
              ? t(SOURCE_LABEL_KEY[view.source ?? ""])
              : (view.source ?? t("settings.tools.program.sourceUnknown"))}
          </p>
          <p className={SETTINGS_NOTE} data-testid={`tool-program-path-${toolId}`}>
            {view.launchEntry}
          </p>
          {view.wrapper && (
            <p className={SETTINGS_NOTE}>{t("settings.tools.program.wrapperNote")}</p>
          )}
          <p className={SETTINGS_HINT}>
            {t("settings.tools.program.version")}：
            {view.version ?? t("settings.tools.program.versionUnknown")}
          </p>
        </>
      )}

      {view && !view.resolved && view.error && (
        <p className="text-xs text-amber-600" data-testid={`tool-program-error-${toolId}`}>
          {view.error.message}
        </p>
      )}
      {error && <p className="text-xs text-red-600">{error}</p>}

      <div className="flex flex-wrap items-center gap-2">
        <Button
          type="button"
          variant="outline"
          size="sm"
          disabled={busy}
          onClick={() => void choosePath()}
        >
          {t("settings.tools.program.choose")}
        </Button>
        {view?.explicitPath && (
          <Button
            type="button"
            variant="ghost"
            size="sm"
            disabled={busy}
            onClick={() => void clearPath()}
          >
            {t("settings.tools.program.clear")}
          </Button>
        )}
      </div>
      <p className={SETTINGS_NOTE}>{t("settings.tools.program.hint")}</p>
    </div>
  );
}
