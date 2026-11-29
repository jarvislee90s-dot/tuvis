import { fetchUiConfig } from "./api";
import {
  isRemotePreferencesPending,
  remotePreferencesKey,
  subscribeRemotePreferences,
} from "./remote-preferences";
import { applyRemoteTheme, applyUiConfig, type UiConfig } from "./theme";

const DEFAULT_REFRESH_INTERVAL_MS = 5000;
const DEFAULT_REQUEST_TIMEOUT_MS = 8000;
type RemoteUiConfig = UiConfig & { hostId?: string };
type FetchUiConfig = (signal?: AbortSignal) => Promise<RemoteUiConfig | null>;

export interface RemoteUiConfigSyncHandle {
  /** 主动核对；只有仍属当前请求、当前主机的结果才可落地。 */
  refresh: () => Promise<boolean>;
  stop: () => void;
}

function expectedHostId(): string | null {
  if (isRemotePreferencesPending()) return null;
  const scope = remotePreferencesKey();
  if (!scope.includes("|")) return null;
  return scope.slice(scope.lastIndexOf("|") + 1);
}

function hasConfirmedHostScope(): boolean {
  return !isRemotePreferencesPending() && remotePreferencesKey().includes("|");
}

/**
 * 主机外观的单飞轮询与 scope 同步。
 *
 * 请求序号防乱序，响应自己的 hostId 防同址换主机污染；超时与 stop 会真正中止
 * 请求。隐藏页不发轮询，可见时立即核对。这里只更新皮肤属性，不重建 React 工作区。
 */
export function startRemoteUiConfigSync(options?: {
  fetchConfig?: FetchUiConfig;
  intervalMs?: number;
  timeoutMs?: number;
  immediate?: boolean;
}): RemoteUiConfigSyncHandle {
  const fetchConfig = options?.fetchConfig ?? fetchUiConfig;
  const intervalMs = options?.intervalMs ?? DEFAULT_REFRESH_INTERVAL_MS;
  const timeoutMs = options?.timeoutMs ?? DEFAULT_REQUEST_TIMEOUT_MS;
  let stopped = false;
  let inFlight = false;
  let requestSeq = 0;
  let activeController: AbortController | null = null;
  let timeout: number | null = null;
  let scope = remotePreferencesKey();

  const clearTimeout = () => {
    if (timeout !== null) window.clearTimeout(timeout);
    timeout = null;
  };
  const invalidate = () => {
    requestSeq += 1;
    inFlight = false;
    activeController?.abort();
    activeController = null;
    clearTimeout();
  };

  const refresh = async (): Promise<boolean> => {
    if (stopped || inFlight) return false;
    const seq = ++requestSeq;
    const requestScope = remotePreferencesKey();
    const requestHostId = expectedHostId();
    const controller = new AbortController();
    inFlight = true;
    activeController = controller;
    timeout = window.setTimeout(() => controller.abort(), timeoutMs);
    const isCurrent = () =>
      !stopped && seq === requestSeq && requestScope === remotePreferencesKey();
    try {
      const response = await fetchConfig(controller.signal);
      if (!isCurrent()) return false;
      if (response !== null && hasConfirmedHostScope() && response.hostId !== requestHostId) {
        // 同址服务已换成 B，但 /host 尚未复核时仍停留在 A scope：拒绝这份响应，
        // 不写 B 的配置；A 的旧外观可继续显示，但本次配置不可核验，来源降为 mirror。
        applyUiConfig(null);
        return false;
      }
      applyUiConfig(
        response === null
          ? null
          : {
              daySkin: response.daySkin,
              nightSkin: response.nightSkin,
              font: response.font,
              radius: response.radius,
              accent: response.accent,
            }
      );
      return true;
    } catch {
      if (!isCurrent()) return false;
      // 普通断连、超时、非法响应均不得继续宣称「主机下发」；保留最后可用外观，
      // 只把来源降为 mirror/default。旧失败同样受序号与 scope 门约束。
      applyUiConfig(null);
      return false;
    } finally {
      if (seq === requestSeq) {
        inFlight = false;
        activeController = null;
        clearTimeout();
      }
    }
  };

  const unsubscribe = subscribeRemotePreferences(() => {
    const nextScope = remotePreferencesKey();
    if (stopped || nextScope === scope) return;
    scope = nextScope;
    invalidate();
    applyRemoteTheme();
    if (document.visibilityState === "visible") void refresh();
  });

  const timer = window.setInterval(() => {
    if (document.visibilityState === "visible") void refresh();
  }, intervalMs);
  const onVisibilityChange = () => {
    if (document.visibilityState === "visible") void refresh();
  };
  document.addEventListener("visibilitychange", onVisibilityChange);

  if (options?.immediate !== false && document.visibilityState === "visible") void refresh();

  return {
    refresh,
    stop: () => {
      if (stopped) return;
      stopped = true;
      invalidate();
      window.clearInterval(timer);
      unsubscribe();
      document.removeEventListener("visibilitychange", onVisibilityChange);
    },
  };
}
