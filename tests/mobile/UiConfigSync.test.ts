// @vitest-environment node
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { installUiConfigTestDom } from "./uiConfigTestDom";
import {
  REMOTE_PREFERENCES_PENDING_SCOPE,
  remotePreferencesHostScope,
  setRemotePreferencesScope,
} from "@/mobile/remote-preferences";
import {
  applyRemoteTheme,
  applyUiConfig,
  currentUiConfig,
  currentUiConfigSource,
  resetUiConfigForTests,
  type UiConfig,
} from "@/mobile/theme";
import { startRemoteUiConfigSync, type RemoteUiConfigSyncHandle } from "@/mobile/ui-config-sync";

const config = (daySkin: string): UiConfig => ({
  daySkin,
  nightSkin: "npure",
  font: "std",
  radius: 12,
  accent: "edge",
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
  setRemotePreferencesScope(REMOTE_PREFERENCES_PENDING_SCOPE);
  resetUiConfigForTests();
  handle = null;
});

afterEach(() => {
  handle?.stop();
  setRemotePreferencesScope(REMOTE_PREFERENCES_PENDING_SCOPE);
  resetUiConfigForTests();
  vi.useRealTimers();
});

describe("UI-C：运行中 UiConfig 有序刷新", () => {
  it("单飞拒绝重复刷新，下一次与间隔刷新按序更新", async () => {
    const first = deferred<UiConfig>();
    const second = deferred<UiConfig>();
    const fetchConfig = vi
      .fn<() => Promise<UiConfig | null>>()
      .mockReturnValueOnce(first.promise)
      .mockReturnValueOnce(second.promise);
    handle = startRemoteUiConfigSync({ fetchConfig, immediate: false, intervalMs: 5000 });

    const oldRequest = handle.refresh();
    const duplicate = handle.refresh();
    expect(await Promise.race([duplicate, Promise.resolve("not-single-flight")])).toBe(false);
    first.resolve(config("lpure"));
    await oldRequest;
    expect(currentUiConfig()?.daySkin).toBe("lpure");

    const newRequest = handle.refresh();
    second.resolve(config("lmist"));
    await newRequest;
    expect(currentUiConfig()?.daySkin).toBe("lmist");

    const third = deferred<UiConfig>();
    fetchConfig.mockReturnValueOnce(third.promise);
    const timer = vi.advanceTimersByTimeAsync(5000);
    third.resolve(config("lpaper"));
    await timer;
    await vi.advanceTimersByTimeAsync(0);
    expect(currentUiConfig()?.daySkin).toBe("lpaper");
  });

  it("A 请求在切到 B 后作废，B 只接受自己的服务器配置", async () => {
    setRemotePreferencesScope(remotePreferencesHostScope("http://localhost", "host-a"));
    applyRemoteTheme("light");
    const a = deferred<UiConfig>();
    const b = deferred<UiConfig>();
    const fetchConfig = vi
      .fn<() => Promise<UiConfig | null>>()
      .mockReturnValueOnce(a.promise)
      .mockReturnValueOnce(b.promise);
    handle = startRemoteUiConfigSync({ fetchConfig, immediate: false });

    const oldRequest = handle.refresh();
    setRemotePreferencesScope(remotePreferencesHostScope("http://localhost", "host-b"));
    a.resolve({ ...config("lpure"), hostId: "host-a" });
    expect(await oldRequest).toBe(false);
    expect(currentUiConfig()).toBeNull();

    b.resolve({ ...config("lmist"), hostId: "host-b" });
    await vi.advanceTimersByTimeAsync(0);
    expect(currentUiConfig()?.daySkin).toBe("lmist");
    expect(fetchConfig).toHaveBeenCalledTimes(2);
  });

  it("服务切到 B 但前端仍是 A scope 时，带 B hostId 的配置不得写入 A", async () => {
    setRemotePreferencesScope(remotePreferencesHostScope("http://localhost", "host-a"));
    applyRemoteTheme("light");
    const fetchConfig = vi.fn<() => Promise<UiConfig | null>>().mockResolvedValue({
      ...config("lmist"),
      hostId: "host-b",
    });
    applyUiConfig(config("lpure"));
    expect(currentUiConfigSource()).toBe("host");
    handle = startRemoteUiConfigSync({ fetchConfig, immediate: false });
    expect(await handle.refresh()).toBe(false);
    expect(currentUiConfig()?.daySkin).toBe("lpure");
    expect(currentUiConfigSource()).toBe("mirror");
    expect(localStorage.getItem("mam-ui-config")).toBeNull();
  });

  it("隐藏页立即启动与 scope 切换均不请求，恢复可见后才核对", async () => {
    document.visibilityState = "hidden";
    const fetchConfig = vi.fn<() => Promise<UiConfig | null>>().mockResolvedValue(config("lpure"));
    handle = startRemoteUiConfigSync({ fetchConfig, immediate: true });
    setRemotePreferencesScope(remotePreferencesHostScope("http://localhost", "host-b"));
    await vi.advanceTimersByTimeAsync(10000);
    expect(fetchConfig).not.toHaveBeenCalled();
    document.visibilityState = "visible";
    (document as unknown as { dispatchEvent: (type: string) => void }).dispatchEvent(
      "visibilitychange"
    );
    await vi.advanceTimersByTimeAsync(0);
    expect(fetchConfig).toHaveBeenCalledTimes(1);
  });

  it("普通读取失败保留当前配置但把来源降为 mirror", async () => {
    applyUiConfig(config("lpure"));
    expect(currentUiConfigSource()).toBe("host");
    const fetchConfig = vi
      .fn<() => Promise<UiConfig | null>>()
      .mockRejectedValue(new Error("offline"));
    handle = startRemoteUiConfigSync({ fetchConfig, immediate: false });
    expect(await handle.refresh()).toBe(false);
    expect(currentUiConfig()?.daySkin).toBe("lpure");
    expect(currentUiConfigSource()).toBe("mirror");
  });

  it("请求单飞；stop 中止在途请求且不再接收第二个定时刷新", async () => {
    const pending = deferred<UiConfig>();
    let requestSignal: AbortSignal | undefined;
    const fetchConfig = vi.fn((signal?: AbortSignal) => {
      requestSignal = signal;
      return pending.promise;
    });
    handle = startRemoteUiConfigSync({ fetchConfig, immediate: false, intervalMs: 5000 });
    const first = handle.refresh();
    const second = handle.refresh();
    expect(await Promise.race([second, Promise.resolve("not-single-flight")])).toBe(false);
    expect(fetchConfig).toHaveBeenCalledTimes(1);
    handle.stop();
    expect(requestSignal?.aborted).toBe(true);
    pending.resolve(config("lpure"));
    expect(await first).toBe(false);
    await vi.advanceTimersByTimeAsync(15000);
    expect(fetchConfig).toHaveBeenCalledTimes(1);
  });

  it("超时中止请求并把可信外观来源降为 mirror", async () => {
    const { applyUiConfig, currentUiConfigSource } = await import("@/mobile/theme");
    applyUiConfig(config("lpure"));
    let requestSignal: AbortSignal | undefined;
    const pending = deferred<UiConfig>();
    const fetchConfig = vi.fn((signal?: AbortSignal) => {
      requestSignal = signal;
      signal?.addEventListener(
        "abort",
        () => pending.reject(new DOMException("Aborted", "AbortError")),
        { once: true }
      );
      return pending.promise;
    });
    handle = startRemoteUiConfigSync({ fetchConfig, immediate: false, timeoutMs: 10 });
    const request = handle.refresh();
    await vi.advanceTimersByTimeAsync(10);
    expect(requestSignal?.aborted).toBe(true);
    expect(await request).toBe(false);
    expect(currentUiConfigSource()).toBe("mirror");
  });

  it("stop 取消定时器与后续结果落地", async () => {
    const pending = deferred<UiConfig>();
    const fetchConfig = vi.fn<() => Promise<UiConfig | null>>().mockReturnValue(pending.promise);
    handle = startRemoteUiConfigSync({ fetchConfig, immediate: false, intervalMs: 5000 });
    const request = handle.refresh();
    handle.stop();
    pending.resolve(config("lpure"));
    expect(await request).toBe(false);
    await vi.advanceTimersByTimeAsync(15000);
    expect(fetchConfig).toHaveBeenCalledTimes(1);
    expect(currentUiConfig()).toBeNull();
  });
});
