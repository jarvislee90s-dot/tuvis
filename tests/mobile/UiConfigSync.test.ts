// @vitest-environment node
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { installUiConfigTestDom } from "./uiConfigTestDom";
import {
  DEFAULT_REMOTE_APPEARANCE,
  refreshRemoteAppearanceEnvironment,
} from "@/mobile/remote-appearance";
import {
  REMOTE_PREFERENCES_PENDING_SCOPE,
  remotePreferencesHostScope,
  setRemotePreferencesScope,
} from "@/mobile/remote-preferences";
import { DEFAULT_UI_CONFIG, currentUiConfig, resetUiConfigForTests } from "@/mobile/theme";
import { startRemoteUiConfigSync, type RemoteUiConfigSyncHandle } from "@/mobile/ui-config-sync";

const config = (daySkin: "lpaper" | "lpure" | "lmist") => ({
  ...DEFAULT_REMOTE_APPEARANCE,
  daySkin,
  nightSkin: "npure" as const,
});

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((done, fail) => {
    resolve = done;
    reject = fail;
  });
  return { promise, resolve, reject };
}

let handle: RemoteUiConfigSyncHandle | null = null;
beforeEach(() => {
  installUiConfigTestDom();
  localStorage.clear();
  vi.useFakeTimers();
  resetUiConfigForTests();
  setRemotePreferencesScope(remotePreferencesHostScope("http://localhost", "host-a"));
  handle = null;
});

afterEach(() => {
  handle?.stop();
  setRemotePreferencesScope(REMOTE_PREFERENCES_PENDING_SCOPE);
  resetUiConfigForTests();
  vi.useRealTimers();
});

describe("S5 UiConfig 主动核对：无后台换肤", () => {
  it("单飞拒绝重复刷新；手动下一次按序更新，不注册轮询", async () => {
    const first = deferred<ReturnType<typeof config> & { hostId: string }>();
    const second = deferred<ReturnType<typeof config> & { hostId: string }>();
    const fetchConfig = vi
      .fn<() => Promise<(ReturnType<typeof config> & { hostId: string }) | null>>()
      .mockReturnValueOnce(first.promise)
      .mockReturnValueOnce(second.promise);
    handle = startRemoteUiConfigSync({ fetchConfig, immediate: false });
    expect(vi.getTimerCount()).toBe(0);
    const oldRequest = handle.refresh();
    expect(await handle.refresh()).toBe(false);
    first.resolve({ ...config("lpure"), hostId: "host-a" });
    expect(await oldRequest).toBe(true);
    expect(currentUiConfig()?.daySkin).toBe("lpure");

    const next = handle.refresh();
    second.resolve({ ...config("lmist"), hostId: "host-a" });
    expect(await next).toBe(true);
    await vi.advanceTimersByTimeAsync(60_000);
    expect(fetchConfig).toHaveBeenCalledTimes(2);
    expect(currentUiConfig()?.daySkin).toBe("lmist");
  });

  it("初读在途时环境变化不阻止主机快照落地", async () => {
    const pending = deferred<ReturnType<typeof config> & { hostId: string }>();
    const fetchConfig = vi.fn(() => pending.promise);
    handle = startRemoteUiConfigSync({ fetchConfig, immediate: true });
    expect(fetchConfig).toHaveBeenCalledTimes(1);
    refreshRemoteAppearanceEnvironment();
    pending.resolve({ ...config("lmist"), hostId: "host-a" });
    await vi.advanceTimersByTimeAsync(0);
    expect(currentUiConfig()?.daySkin).toBe("lmist");
  });

  it("A 请求切到 B 后作废，B 只接受自己的快照", async () => {
    const a = deferred<ReturnType<typeof config> & { hostId: string }>();
    const b = deferred<ReturnType<typeof config> & { hostId: string }>();
    const fetchConfig = vi
      .fn<() => Promise<ReturnType<typeof config> & { hostId: string }>>()
      .mockReturnValueOnce(a.promise)
      .mockReturnValueOnce(b.promise);
    handle = startRemoteUiConfigSync({ fetchConfig, immediate: false });
    const oldRequest = handle.refresh();
    setRemotePreferencesScope(remotePreferencesHostScope("http://localhost", "host-b"));
    a.resolve({ ...config("lpure"), hostId: "host-a" });
    expect(await oldRequest).toBe(false);
    expect(currentUiConfig()).toEqual(DEFAULT_UI_CONFIG);

    b.resolve({ ...config("lmist"), hostId: "host-b" });
    await vi.advanceTimersByTimeAsync(0);
    expect(currentUiConfig()?.daySkin).toBe("lmist");
    expect(fetchConfig).toHaveBeenCalledTimes(2);
  });

  it("服务返回 B hostId 而原目标是 A 时拒绝落地", async () => {
    const fetchConfig = vi.fn(async () => ({ ...config("lmist"), hostId: "host-b" }));
    handle = startRemoteUiConfigSync({ fetchConfig, immediate: false });
    expect(await handle.refresh()).toBe(false);
    expect(currentUiConfig()).toEqual(DEFAULT_UI_CONFIG);
    expect(localStorage.getItem("mam-ui-config")).toBeNull();
  });

  it("隐藏页启动与 scope 切换均不请求；visibilitychange 不触发后台换肤", async () => {
    document.visibilityState = "hidden";
    const fetchConfig = vi.fn(async () => ({ ...config("lpure"), hostId: "host-b" }));
    handle = startRemoteUiConfigSync({ fetchConfig, immediate: true });
    setRemotePreferencesScope(remotePreferencesHostScope("http://localhost", "host-b"));
    document.visibilityState = "visible";
    (document as unknown as { dispatchEvent: (type: string) => void }).dispatchEvent(
      "visibilitychange"
    );
    await vi.advanceTimersByTimeAsync(60_000);
    expect(fetchConfig).not.toHaveBeenCalled();
  });

  it("读取失败保留当前草稿和已存基线", async () => {
    const healthy = startRemoteUiConfigSync({
      fetchConfig: async () => ({ ...config("lpure"), hostId: "host-a" }),
      immediate: false,
    });
    expect(await healthy.refresh()).toBe(true);
    healthy.stop();
    handle = startRemoteUiConfigSync({
      fetchConfig: async () => {
        throw new Error("offline");
      },
      immediate: false,
    });
    expect(await handle.refresh()).toBe(false);
    expect(currentUiConfig()?.daySkin).toBe("lpure");
  });

  it("stop 中止在途请求，迟到结果不落地", async () => {
    const pending = deferred<ReturnType<typeof config> & { hostId: string }>();
    let requestSignal: AbortSignal | undefined;
    const fetchConfig = vi.fn((signal?: AbortSignal) => {
      requestSignal = signal;
      return pending.promise;
    });
    handle = startRemoteUiConfigSync({ fetchConfig, immediate: false });
    const request = handle.refresh();
    handle.stop();
    expect(requestSignal?.aborted).toBe(true);
    pending.resolve({ ...config("lpure"), hostId: "host-a" });
    expect(await request).toBe(false);
    await vi.advanceTimersByTimeAsync(60_000);
    expect(fetchConfig).toHaveBeenCalledTimes(1);
    expect(currentUiConfig()).toEqual(DEFAULT_UI_CONFIG);
  });

  it("超时中止请求，不误报读取成功", async () => {
    let requestSignal: AbortSignal | undefined;
    const pending = deferred<ReturnType<typeof config> & { hostId: string }>();
    const fetchConfig = vi.fn((signal?: AbortSignal) => {
      requestSignal = signal;
      signal?.addEventListener(
        "abort",
        () => pending.reject(new DOMException("Aborted", "AbortError")),
        {
          once: true,
        }
      );
      return pending.promise;
    });
    handle = startRemoteUiConfigSync({ fetchConfig, immediate: false, timeoutMs: 10 });
    const request = handle.refresh();
    await vi.advanceTimersByTimeAsync(10);
    expect(requestSignal?.aborted).toBe(true);
    expect(await request).toBe(false);
  });
});
