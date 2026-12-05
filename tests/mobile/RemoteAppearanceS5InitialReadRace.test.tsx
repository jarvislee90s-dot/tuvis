import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import RemoteSettings from "@/mobile/RemoteSettings";
import { rememberConfirmedHostId, resetConfirmedHostIdForTests } from "@/mobile/api";
import {
  DEFAULT_REMOTE_APPEARANCE,
  beginRemoteAppearanceSave,
  currentRemoteAppearance,
  currentRemoteAppearanceState,
  currentSavedRemoteAppearance,
  parseRemoteAppearance,
  receiveRemoteAppearance,
  type RemoteAppearanceSnapshot,
} from "@/mobile/remote-appearance";
import {
  REMOTE_PREFERENCES_PENDING_SCOPE,
  remotePreferencesHostScope,
  setRemotePreferencesScope,
} from "@/mobile/remote-preferences";
import { applyRemoteTheme, resetUiConfigForTests } from "@/mobile/theme";
import { startRemoteUiConfigSync, type RemoteUiConfigSyncHandle } from "@/mobile/ui-config-sync";

const HOST_A = remotePreferencesHostScope("http://127.0.0.1:4177", "host-a");
const HOST_SNAPSHOT: RemoteAppearanceSnapshot = {
  theme: "dark",
  textSize: "compact",
  uiScale: 110,
  daySkin: "lpure",
  nightSkin: "ndeep",
  font: "serif",
  radius: 18,
  accent: "top",
};

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((done, fail) => {
    resolve = done;
    reject = fail;
  });
  return { promise, resolve, reject };
}

function jsonResponse(snapshot: RemoteAppearanceSnapshot): Response {
  return new Response(JSON.stringify({ ...snapshot, hostId: "host-a" }), { status: 200 });
}

let handle: RemoteUiConfigSyncHandle | null = null;
beforeEach(() => {
  localStorage.clear();
  sessionStorage.clear();
  Object.defineProperty(window, "matchMedia", {
    configurable: true,
    writable: true,
    value: (query: string) => ({
      matches: false,
      media: query,
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
      addListener: vi.fn(),
      removeListener: vi.fn(),
      dispatchEvent: vi.fn(),
    }),
  });
  resetUiConfigForTests();
  setRemotePreferencesScope(HOST_A);
  resetConfirmedHostIdForTests();
  rememberConfirmedHostId("host-a");
  applyRemoteTheme("light");
  handle = null;
});

afterEach(() => {
  handle?.stop();
  cleanup();
  setRemotePreferencesScope(REMOTE_PREFERENCES_PENDING_SCOPE);
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("S5 初读前保存的字段来源与合并回执", () => {
  it("GET 未返回时只提交编辑字段，采用完整合并回执并拒绝迟到初读", async () => {
    const initialRead = deferred<RemoteAppearanceSnapshot & { hostId: string }>();
    const fetchConfig = vi.fn(() => initialRead.promise);
    handle = startRemoteUiConfigSync({ fetchConfig, immediate: false });
    const readRequest = handle.refresh();
    const bodies: Array<Record<string, unknown>> = [];
    const merged = { ...HOST_SNAPSHOT, textSize: "large" as const };
    vi.stubGlobal(
      "fetch",
      vi.fn(async (_input: RequestInfo | URL, init?: RequestInit) => {
        const body = JSON.parse(String(init?.body)) as Record<string, unknown>;
        bodies.push(body);
        if (bodies.length === 1) return jsonResponse(merged);
        const snapshot = parseRemoteAppearance(body);
        if (snapshot === null) throw new Error("complete save snapshot required");
        return jsonResponse(snapshot);
      })
    );

    render(<RemoteSettings onBack={vi.fn()} />);
    fireEvent.click(screen.getByTestId("text-size-option-large"));
    fireEvent.click(screen.getByTestId("appearance-save"));
    await waitFor(() => expect(currentRemoteAppearanceState().saveState).toBe("saved"));

    expect(bodies[0]).toMatchObject({
      textSize: "large",
      baseKnown: false,
      editedFields: ["textSize"],
      expectedHostId: "host-a",
    });
    // 未编辑字段可与默认草稿不同：它们来自服务端当前主机，不构成回执不匹配。
    expect(currentSavedRemoteAppearance()).toEqual(merged);
    expect(currentRemoteAppearance()).toEqual(merged);

    initialRead.resolve({ ...HOST_SNAPSHOT, hostId: "host-a" });
    expect(await readRequest).toBe(false);
    expect(currentRemoteAppearance()).toEqual(merged);
    expect(currentSavedRemoteAppearance()).toEqual(merged);

    // 合并回执已建立完整基线，下一次保存恢复旧的全快照线协议。
    fireEvent.click(screen.getByTestId("ui-scale-option-125"));
    fireEvent.click(screen.getByTestId("appearance-save"));
    await waitFor(() => expect(currentRemoteAppearanceState().saveState).toBe("saved"));
    expect(bodies).toHaveLength(2);
    expect(bodies[1]).not.toHaveProperty("baseKnown");
    expect(bodies[1]).not.toHaveProperty("editedFields");
    expect(currentSavedRemoteAppearance()).toEqual({ ...merged, uiScale: 125 });
  });

  it("未知基线回执只要编辑字段不一致就保持 unknown", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => jsonResponse({ ...HOST_SNAPSHOT, textSize: "standard" }))
    );
    render(<RemoteSettings onBack={vi.fn()} />);
    fireEvent.click(screen.getByTestId("text-size-option-large"));
    fireEvent.click(screen.getByTestId("appearance-save"));

    await waitFor(() => expect(currentRemoteAppearanceState().saveState).toBe("unknown"));
    expect(currentSavedRemoteAppearance()).toEqual(DEFAULT_REMOTE_APPEARANCE);
    expect(currentRemoteAppearance().textSize).toBe("large");
    expect(screen.getByTestId("appearance-save")).toBeDisabled();
  });

  it("已知基线仍要求完整回执一致，未编辑字段漂移也为 unknown", async () => {
    receiveRemoteAppearance(HOST_SNAPSHOT);
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => jsonResponse({ ...HOST_SNAPSHOT, textSize: "large", accent: "none" }))
    );
    render(<RemoteSettings onBack={vi.fn()} />);
    fireEvent.click(screen.getByTestId("text-size-option-large"));
    fireEvent.click(screen.getByTestId("appearance-save"));

    await waitFor(() => expect(currentRemoteAppearanceState().saveState).toBe("unknown"));
    expect(currentSavedRemoteAppearance()).toEqual(HOST_SNAPSHOT);
    expect(currentRemoteAppearance()).toEqual({ ...HOST_SNAPSHOT, textSize: "large" });
  });

  it("合并回执补全草稿但保留保存期间后改，后续 provenance 只含后改字段", async () => {
    const pending = deferred<Response>();
    vi.stubGlobal(
      "fetch",
      vi.fn(() => pending.promise)
    );
    render(<RemoteSettings onBack={vi.fn()} />);
    fireEvent.click(screen.getByTestId("text-size-option-large"));
    fireEvent.click(screen.getByTestId("appearance-save"));
    fireEvent.click(screen.getByTestId("ui-scale-option-125"));

    const merged = { ...HOST_SNAPSHOT, textSize: "large" as const };
    pending.resolve(jsonResponse(merged));
    await waitFor(() => expect(currentSavedRemoteAppearance()).toEqual(merged));

    expect(currentRemoteAppearance()).toEqual({ ...merged, uiScale: 125 });
    expect(currentRemoteAppearanceState().saveState).toBe("dirty");
    const next = beginRemoteAppearanceSave();
    expect(next).not.toBeNull();
    expect(next?.baseKnown).toBe(true);
    expect(next?.editedFields).toEqual(["uiScale"]);
    expect(next?.snapshot).toEqual({ ...merged, uiScale: 125 });
  });
});
