import { fetchUiConfig, type RemoteUiConfigResponse } from "./api";
import {
  currentRemoteAppearanceMutationVersion,
  currentRemoteAppearanceScope,
  receiveRemoteAppearance,
} from "./remote-appearance";
import {
  isRemotePreferencesPending,
  remotePreferencesKey,
  subscribeRemotePreferences,
} from "./remote-preferences";

const DEFAULT_REQUEST_TIMEOUT_MS = 8000;
type FetchUiConfig = (signal?: AbortSignal) => Promise<RemoteUiConfigResponse | null>;

export interface RemoteUiConfigSyncHandle {
  /** 主动只读核对；已打开页面不做后台轮询换肤。 */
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

/** S5：启动与主机 scope 首次确认时读取一次；无定时器、focus 或 visibilitychange 后台换肤。 */
export function startRemoteUiConfigSync(options?: {
  fetchConfig?: FetchUiConfig;
  timeoutMs?: number;
  immediate?: boolean;
}): RemoteUiConfigSyncHandle {
  const fetchConfig = options?.fetchConfig ?? fetchUiConfig;
  const timeoutMs = options?.timeoutMs ?? DEFAULT_REQUEST_TIMEOUT_MS;
  let stopped = false;
  let inFlight = false;
  let requestSeq = 0;
  let activeController: AbortController | null = null;
  let timeout: number | null = null;
  let scope = remotePreferencesKey();

  const clearRequestTimeout = () => {
    if (timeout !== null) window.clearTimeout(timeout);
    timeout = null;
  };
  const invalidate = () => {
    requestSeq += 1;
    inFlight = false;
    activeController?.abort();
    activeController = null;
    clearRequestTimeout();
  };

  const refresh = async (): Promise<boolean> => {
    if (stopped || inFlight || !hasConfirmedHostScope()) return false;
    const seq = ++requestSeq;
    const requestScope = currentRemoteAppearanceScope();
    const requestMutationVersion = currentRemoteAppearanceMutationVersion();
    const requestHostId = expectedHostId();
    const controller = new AbortController();
    inFlight = true;
    activeController = controller;
    timeout = window.setTimeout(() => controller.abort(), timeoutMs);
    const isCurrent = () =>
      !stopped && seq === requestSeq && requestScope === currentRemoteAppearanceScope();
    try {
      const response = await fetchConfig(controller.signal);
      if (!isCurrent()) return false;
      if (response === null || response.hostId !== requestHostId) return false;
      const { hostId: _hostId, ...snapshot } = response;
      return receiveRemoteAppearance(snapshot, requestMutationVersion);
    } catch {
      return false;
    } finally {
      if (seq === requestSeq) {
        inFlight = false;
        activeController = null;
        clearRequestTimeout();
      }
    }
  };

  const unsubscribe = subscribeRemotePreferences(() => {
    const nextScope = remotePreferencesKey();
    if (stopped || nextScope === scope) return;
    scope = nextScope;
    invalidate();
    if (document.visibilityState === "visible") void refresh();
  });

  if (options?.immediate !== false && document.visibilityState === "visible") void refresh();

  return {
    refresh,
    stop: () => {
      if (stopped) return;
      stopped = true;
      invalidate();
      unsubscribe();
    },
  };
}
