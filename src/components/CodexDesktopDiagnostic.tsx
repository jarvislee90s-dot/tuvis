import { useTranslation } from "react-i18next";
import type { CodexDesktopObservation, WindowsCodexTextStatus } from "@/lib/api/remote";
import {
  windowsCodexTextDiagnosticCopy,
  windowsCodexTextReasonCopy,
} from "@/lib/codex-windows-text-status";

// M2 · Windows Codex App 纯文本路由的**只读诊断分组**。
//
// 纪律（设计 §4）：
// - **只读**：不写设置、不判路由、不触发任何探测；
// - **独立分组**：与旧的 Desktop IPC / AX 观察分组并列，不混进旧观察里；
// - 文案从**同一键表**消费（`mobile.codex.windowsText.*`）——桌面设置卡与移动端
//   共用同一批键，不各写各的。
//
// 「五个状态不合成一个『原生开关绿灯』」：偏好与环境可同时呈现；一个线程至多有
// 一种当前资格展示。这里把**偏好**（两行）与**运行态**（环境 / 资格 / 原因）
// 分开渲染，不给任何一方冒充另一方。
export default function CodexDesktopDiagnostic({
  observation,
  windowsText,
}: {
  observation: CodexDesktopObservation;
  /** 可选：Windows 文本路由的服务端投影。缺席 = 该构建无此能力（如实不渲染）。 */
  windowsText?: WindowsCodexTextStatus | null;
}) {
  const { t } = useTranslation();
  return (
    <>
      <div data-testid="codex-desktop-observation" className="space-y-0.5 text-xs">
        <p>
          {t("mobile.codex.adapt.diag_endpoint")} ·{" "}
          {t(
            observation.endpoint === "connected"
              ? "mobile.codex.adapt.diag_connected"
              : "mobile.codex.adapt.diag_ownership_unknown"
          )}
        </p>
        <p>
          {t("mobile.codex.adapt.diag_macos_accessibility")} ·{" "}
          {t(
            observation.accessibility === "authorized"
              ? "mobile.codex.adapt.diag_authorized"
              : observation.accessibility === "not_authorized"
                ? "mobile.codex.adapt.diag_not_authorized"
                : "mobile.codex.adapt.diag_not_applicable"
          )}
        </p>
        <p>
          {t("mobile.codex.adapt.diag_thread")} ·{" "}
          {t(
            observation.thread === "ipc_observed"
              ? "mobile.codex.adapt.diag_ipc_observed"
              : observation.thread === "stale"
                ? "mobile.codex.adapt.diag_stale"
                : "mobile.codex.adapt.diag_unknown"
          )}
        </p>
      </div>
      {windowsText && (
        <div data-testid="codex-windows-text-diagnostic" className="space-y-0.5 text-xs">
          <p className="font-medium">{t("mobile.codex.windowsText.diagnosticTitle")}</p>
          {windowsText.preferences ? (
            <>
              <p data-testid="codex-windows-text-native-pref">
                {t("mobile.codex.windowsText.nativePreference")} ·{" "}
                {windowsText.preferences.nativeThread.effective
                  ? t("mobile.codex.windowsText.enabled")
                  : t("mobile.codex.windowsText.disabled")}
              </p>
              <p data-testid="codex-windows-text-ipc-pref">
                {t("mobile.codex.windowsText.ipcPreference")} ·{" "}
                {windowsText.preferences.ipcTextCompat.effective
                  ? t("mobile.codex.windowsText.enabled")
                  : t("mobile.codex.windowsText.disabled")}
              </p>
            </>
          ) : (
            // 读取不可证：**不伪造缺省偏好**（缺省伪装成用户的显式选择 = 谎报）。
            <p data-testid="codex-windows-text-settings-unavailable">
              {t("mobile.codex.windowsText.settingsUnavailable")}
            </p>
          )}
          {windowsText.environment === "scoped_native" && (
            <p data-testid="codex-windows-text-scoped-runtime">
              {t("mobile.codex.windowsText.scopedRuntime")}
            </p>
          )}
          {windowsText.environment === "scoped_without_native" && (
            <p data-testid="codex-windows-text-not-assembled">
              {t("mobile.codex.windowsText.notAssembled")}
            </p>
          )}
          {windowsText.environment === "ordinary_native" && (
            <p data-testid="codex-windows-text-ordinary-native">
              {t("mobile.codex.windowsText.ordinaryRuntime")}
            </p>
          )}
          {windowsText.environment === "inactive" && (
            <p data-testid="codex-windows-text-env-inactive">
              {t("mobile.codex.windowsText.environmentInactive")}
            </p>
          )}
          {windowsText.presentation === "native_ready" && (
            <p data-testid="codex-windows-text-native-ready">
              {t("mobile.codex.windowsText.nativeReady")}
            </p>
          )}
          {windowsText.presentation === "ipc_compat" && (
            <p data-testid="codex-windows-text-ipc-compat">
              {t("mobile.codex.windowsText.ipcCompat")}
            </p>
          )}
          {windowsText.presentation === "thread_ineligible" && (
            <p data-testid="codex-windows-text-thread-ineligible">
              {t("mobile.codex.windowsText.threadIneligible")}
            </p>
          )}
          {/* 未知原因码不上屏：只给「线程无资格」一句。 */}
          {windowsText.presentation === "thread_ineligible" && windowsText.reasonCode && (
            <p data-testid="codex-windows-text-reason" className="text-muted-foreground">
              {windowsCodexTextReasonCopy(windowsText.reasonCode)}
            </p>
          )}
          {/* 诊断细码：比主码更精确（证据待登记/已撤销、探针在飞等）；表外不渲染。 */}
          {windowsCodexTextDiagnosticCopy(windowsText.diagnosticCode) && (
            <p data-testid="codex-windows-text-diagnostic" className="text-muted-foreground">
              {windowsCodexTextDiagnosticCopy(windowsText.diagnosticCode)}
            </p>
          )}
        </div>
      )}
    </>
  );
}
