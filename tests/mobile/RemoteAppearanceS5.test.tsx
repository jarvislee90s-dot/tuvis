import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import RemoteSettings from "@/mobile/RemoteSettings";
import {
  ApiError,
  rememberConfirmedHostId,
  resetConfirmedHostIdForTests,
  saveUiConfig,
} from "@/mobile/api";
import {
  DEFAULT_REMOTE_APPEARANCE,
  beginRemoteAppearanceSave,
  currentRemoteAppearance,
  currentRemoteAppearanceState,
  currentSavedRemoteAppearance,
  finishRemoteAppearanceSave,
  receiveRemoteAppearance,
  setRemoteAppearanceScope,
  updateRemoteAppearance,
} from "@/mobile/remote-appearance";
import {
  remotePreferencesHostScope,
  remotePreferencesKey,
  setRemotePreferencesScope,
  updateRemotePreferences,
} from "@/mobile/remote-preferences";
import { applyRemoteTheme, resetUiConfigForTests } from "@/mobile/theme";
import { startRemoteUiConfigSync } from "@/mobile/ui-config-sync";
import { pinZhNavigator } from "./pinZhNavigator";

const ORIGIN = "http://127.0.0.1:4177";
const HOST_A = remotePreferencesHostScope(ORIGIN, "host-a");
const HOST_B = remotePreferencesHostScope(ORIGIN, "host-b");
const HOST_CONFIG = {
  ...DEFAULT_REMOTE_APPEARANCE,
  theme: "light" as const,
  daySkin: "lpure" as const,
  nightSkin: "npure" as const,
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

let unpin: () => void;
beforeAll(async () => {
  unpin = await pinZhNavigator();
});
afterAll(() => unpin());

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
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("S5 本页内存草稿与主机已存基线", () => {
  it("编辑立即生效但不写浏览器草稿、不广播、不发宿主写请求", () => {
    const fetchSpy = vi.fn();
    vi.stubGlobal("fetch", fetchSpy);
    const broadcast = vi.fn();
    vi.stubGlobal("BroadcastChannel", broadcast);
    const post = vi.spyOn(window, "postMessage").mockImplementation(() => {});

    render(<RemoteSettings onBack={vi.fn()} />);
    fireEvent.click(screen.getByTestId("theme-option-light"));
    fireEvent.click(screen.getByTestId("day-skin-option-lmist"));
    fireEvent.click(screen.getByTestId("text-size-option-large"));
    fireEvent.click(screen.getByTestId("ui-scale-option-125"));

    expect(currentRemoteAppearance()).toMatchObject({
      daySkin: "lmist",
      textSize: "large",
      uiScale: 125,
    });
    expect(document.documentElement.dataset.skin).toBe("lmist");
    expect(screen.getByTestId("appearance-save-status").textContent).toContain("未保存");
    expect(screen.getByTestId("appearance-save")).toBeEnabled();
    expect(fetchSpy).not.toHaveBeenCalled();
    expect(broadcast).not.toHaveBeenCalled();
    expect(post).not.toHaveBeenCalled();
    expect(localStorage.length).toBe(0);
    expect(sessionStorage.length).toBe(0);
  });

  it("模拟刷新/切主机丢弃草稿；切回不恢复旧主机草稿或已存值", () => {
    updateRemoteAppearance({ daySkin: "lmist", textSize: "large" });
    setRemoteAppearanceScope("pending");
    expect(currentRemoteAppearance()).toEqual(DEFAULT_REMOTE_APPEARANCE);
    setRemoteAppearanceScope(HOST_B);
    expect(currentRemoteAppearance()).toEqual(DEFAULT_REMOTE_APPEARANCE);
    setRemoteAppearanceScope(HOST_A);
    expect(currentRemoteAppearance()).toEqual(DEFAULT_REMOTE_APPEARANCE);
  });

  it("编辑前发起的迟到读回被 revision 拒绝，不覆盖后选内容", async () => {
    const pending = deferred<typeof HOST_CONFIG & { hostId: string }>();
    const fetchConfig = vi.fn(() => pending.promise);
    const handle = startRemoteUiConfigSync({ fetchConfig, immediate: false });
    const request = handle.refresh();
    updateRemoteAppearance({ daySkin: "lmist" });
    pending.resolve({ ...HOST_CONFIG, hostId: "host-a" });
    expect(await request).toBe(false);
    expect(currentRemoteAppearance().daySkin).toBe("lmist");
    expect(currentSavedRemoteAppearance()).toEqual(DEFAULT_REMOTE_APPEARANCE);
    expect(fetchConfig).toHaveBeenCalledTimes(1);
    handle.stop();
  });

  it("显式保存只发一次 PUT，提交点击时完整组合并绑定原 hostId", async () => {
    const fetchSpy = vi.fn(async (_input: RequestInfo | URL, init?: RequestInit) => {
      const body = JSON.parse(String(init?.body)) as Record<string, unknown>;
      expect(init?.method).toBe("PUT");
      expect(body).toMatchObject({
        theme: "dark",
        textSize: "large",
        uiScale: 125,
        daySkin: "lmist",
        nightSkin: "ndeep",
        font: "round",
        radius: 22,
        accent: "tint",
        expectedHostId: "host-a",
      });
      delete body.expectedHostId;
      return new Response(JSON.stringify({ ...body, hostId: "host-a" }), { status: 200 });
    });
    vi.stubGlobal("fetch", fetchSpy);
    render(<RemoteSettings onBack={vi.fn()} />);
    for (const id of [
      "theme-option-dark",
      "text-size-option-large",
      "ui-scale-option-125",
      "night-skin-option-ndeep",
      "skin-font-option-round",
      "skin-radius-option-22",
      "skin-accent-option-tint",
    ]) {
      fireEvent.click(screen.getByTestId(id));
    }
    // 白天底色保留各自值；夜间编辑不清白天选择。
    fireEvent.click(screen.getByTestId("theme-option-light"));
    fireEvent.click(screen.getByTestId("day-skin-option-lmist"));
    fireEvent.click(screen.getByTestId("theme-option-dark"));
    fireEvent.click(screen.getByTestId("appearance-save"));

    await waitFor(() =>
      expect(screen.getByTestId("appearance-save-status").textContent).toContain("已保存")
    );
    expect(fetchSpy).toHaveBeenCalledTimes(1);
    expect(currentSavedRemoteAppearance()).toEqual(currentRemoteAppearance());
    expect(screen.getByTestId("appearance-save")).toBeDisabled();
  });

  it("保存期间继续编辑：成功回执只结算点击快照，后改仍未保存", async () => {
    const pending = deferred<Response>();
    vi.stubGlobal(
      "fetch",
      vi.fn(() => pending.promise)
    );
    render(<RemoteSettings onBack={vi.fn()} />);
    fireEvent.click(screen.getByTestId("text-size-option-large"));
    fireEvent.click(screen.getByTestId("appearance-save"));
    fireEvent.click(screen.getByTestId("ui-scale-option-125"));
    const clicked = { ...DEFAULT_REMOTE_APPEARANCE, textSize: "large" as const };
    pending.resolve(
      new Response(JSON.stringify({ ...clicked, hostId: "host-a" }), { status: 200 })
    );

    await waitFor(() => expect(currentSavedRemoteAppearance().textSize).toBe("large"));
    expect(currentSavedRemoteAppearance().uiScale).toBe(100);
    expect(currentRemoteAppearance().uiScale).toBe(125);
    expect(screen.getByTestId("appearance-save-status").textContent).toContain("未保存");
    expect(screen.getByTestId("appearance-save")).toBeEnabled();
  });

  it("保存期间回退/再改不提前解除 saving，第二笔只能在前笔结算后按序提交", async () => {
    const first = deferred<Response>();
    const second = deferred<Response>();
    const bodies: Array<Record<string, unknown>> = [];
    let calls = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (_input: RequestInfo | URL, init?: RequestInit) => {
        bodies.push(JSON.parse(String(init?.body)) as Record<string, unknown>);
        calls += 1;
        return calls === 1 ? first.promise : second.promise;
      })
    );
    render(<RemoteSettings onBack={vi.fn()} />);
    fireEvent.click(screen.getByTestId("text-size-option-large"));
    fireEvent.click(screen.getByTestId("appearance-save"));
    fireEvent.click(screen.getByTestId("text-size-option-standard"));
    fireEvent.click(screen.getByTestId("ui-scale-option-125"));

    expect(currentRemoteAppearanceState().saveState).toBe("saving");
    expect(screen.getByTestId("appearance-save")).toBeDisabled();
    expect(beginRemoteAppearanceSave()).toBeNull();
    expect(calls).toBe(1);
    first.resolve(
      new Response(
        JSON.stringify({
          ...DEFAULT_REMOTE_APPEARANCE,
          textSize: "large",
          hostId: "host-a",
        }),
        { status: 200 }
      )
    );
    await waitFor(() => expect(currentRemoteAppearanceState().saveState).toBe("dirty"));
    expect(currentSavedRemoteAppearance().textSize).toBe("large");
    expect(currentRemoteAppearance().uiScale).toBe(125);

    fireEvent.click(screen.getByTestId("appearance-save"));
    second.resolve(
      new Response(
        JSON.stringify({
          ...DEFAULT_REMOTE_APPEARANCE,
          textSize: "standard",
          uiScale: 125,
          hostId: "host-a",
        }),
        { status: 200 }
      )
    );
    await waitFor(() => expect(currentRemoteAppearanceState().saveState).toBe("saved"));
    expect(calls).toBe(2);
    expect(bodies.map((body) => [body.textSize, body.uiScale])).toEqual([
      ["large", 100],
      ["standard", 125],
    ]);
    expect(currentSavedRemoteAppearance()).toEqual(currentRemoteAppearance());
  });

  it("失败与结果未知都保留预览；切主机后的旧回执不能结算新主机", async () => {
    const ticket = beginRemoteAppearanceSave();
    expect(ticket).not.toBeNull();
    if (ticket === null) throw new Error("save ticket required");
    updateRemoteAppearance({ daySkin: "lmist" });
    expect(finishRemoteAppearanceSave(ticket, "unknown")).toBe(true);
    expect(currentRemoteAppearanceState().saveState).toBe("unknown");
    expect(currentRemoteAppearance().daySkin).toBe("lmist");
    expect(beginRemoteAppearanceSave()).toBeNull();
    receiveRemoteAppearance(DEFAULT_REMOTE_APPEARANCE);

    const stale = beginRemoteAppearanceSave();
    expect(stale).not.toBeNull();
    if (stale === null) throw new Error("stale save ticket required");
    setRemoteAppearanceScope(HOST_B);
    expect(finishRemoteAppearanceSave(stale, "saved")).toBe(false);
    expect(currentSavedRemoteAppearance()).toEqual(DEFAULT_REMOTE_APPEARANCE);
  });

  it.each([
    ["主机不匹配", JSON.stringify({ ...DEFAULT_REMOTE_APPEARANCE, hostId: "host-b" })],
    ["快照无效", JSON.stringify({ hostId: "host-a", theme: "invalid" })],
    ["JSON 无效", "{"],
  ])("200 回执%s时进入未知状态，只读核对保留草稿并更新基线", async (_label, body) => {
    const fetchSpy = vi
      .fn()
      .mockResolvedValueOnce(new Response(body, { status: 200 }))
      .mockResolvedValueOnce(
        new Response(JSON.stringify({ ...HOST_CONFIG, hostId: "host-a" }), { status: 200 })
      );
    vi.stubGlobal("fetch", fetchSpy);
    render(<RemoteSettings onBack={vi.fn()} />);
    fireEvent.click(screen.getByTestId("text-size-option-large"));
    fireEvent.click(screen.getByTestId("appearance-save"));
    await waitFor(() =>
      expect(screen.getByTestId("appearance-save-bar")).toHaveAttribute("data-state", "unknown")
    );
    expect(screen.getByTestId("appearance-save")).toBeDisabled();
    fireEvent.click(screen.getByTestId("appearance-recheck"));
    await waitFor(() => expect(currentSavedRemoteAppearance()).toEqual(HOST_CONFIG));
    expect(currentRemoteAppearance().textSize).toBe("large");
    expect(screen.getByTestId("appearance-save-bar")).not.toHaveAttribute("data-state", "unknown");
    expect(screen.getByTestId("appearance-save")).toBeEnabled();
    expect(fetchSpy).toHaveBeenCalledTimes(2);
    expect(fetchSpy.mock.calls[0][0]).toBe("/m/api/v1/ui-config");
    expect(fetchSpy.mock.calls[0][1].method).toBe("PUT");
    expect(fetchSpy.mock.calls[1][0]).toBe("/m/api/v1/ui-config");
    expect(fetchSpy.mock.calls[1][1].method ?? "GET").toBe("GET");
  });

  it("保存请求超时中止 fetch 并以未知网络结果结束", async () => {
    let signal: AbortSignal | undefined;
    vi.stubGlobal(
      "fetch",
      vi.fn((_input: RequestInfo | URL, init?: RequestInit) => {
        signal = init?.signal ?? undefined;
        return new Promise<Response>((_resolve, reject) => {
          signal?.addEventListener(
            "abort",
            () => reject(new DOMException("Aborted", "AbortError")),
            { once: true }
          );
        });
      })
    );
    const result = saveUiConfig(DEFAULT_REMOTE_APPEARANCE, "host-a", undefined, {
      baseKnown: true,
      editedFields: [],
      timeoutMs: 20,
    }).catch((error: unknown) => error);
    const error: unknown = await result;
    expect(signal?.aborted).toBe(true);
    expect(error).toBeInstanceOf(ApiError);
    expect((error as ApiError).status).toBeNull();
  });

  it("主机返回与点击快照不一致时按结果未知，不冒充保存成功", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(
        async () =>
          new Response(JSON.stringify({ ...HOST_CONFIG, hostId: "host-a" }), { status: 200 })
      )
    );
    render(<RemoteSettings onBack={vi.fn()} />);
    fireEvent.click(screen.getByTestId("text-size-option-large"));
    fireEvent.click(screen.getByTestId("appearance-save"));
    await waitFor(() => expect(currentRemoteAppearanceState().saveState).toBe("unknown"));
    expect(currentSavedRemoteAppearance()).toEqual(DEFAULT_REMOTE_APPEARANCE);
    expect(currentRemoteAppearance().textSize).toBe("large");
    expect(screen.getByTestId("appearance-save")).toBeDisabled();
  });
});

describe("S4 唯一实时预览与 S1/S2 分组", () => {
  it("基本设置只有界面大小/提示音/附件；外观区含主题/字号/四组皮肤", () => {
    render(<RemoteSettings onBack={vi.fn()} />);
    expect(screen.getByText("基本设置")).toBeTruthy();
    expect(screen.getByText("外观设置")).toBeTruthy();
    expect(screen.getByTestId("ui-scale-option-100")).toBeTruthy();
    expect(screen.getByTestId("sound-pref-toggle")).toBeTruthy();
    expect(screen.getByTestId("attachment-pref-toggle")).toBeTruthy();
    expect(screen.getByTestId("theme-option-system")).toBeTruthy();
    expect(screen.getByTestId("text-size-option-standard")).toBeTruthy();
    expect(screen.getByTestId("skin-font-option-std")).toBeTruthy();
    expect(screen.getByTestId("skin-radius-option-12")).toBeTruthy();
    expect(screen.getByTestId("skin-accent-option-edge")).toBeTruthy();
    expect(screen.getAllByTestId("remote-settings-preview")).toHaveLength(1);
    expect(screen.queryByText("模拟窄屏")).toBeNull();
  });

  it("预览按看板→对话→文件排列，三处阅读样例同倍率，发送控件不挂阅读倍率", () => {
    render(<RemoteSettings onBack={vi.fn()} />);
    fireEvent.click(screen.getByTestId("text-size-option-large"));
    for (const id of ["preview-tool-summary", "preview-tool-args", "preview-assistant-text"]) {
      const element = screen.getByTestId(id);
      const scaled = element.closest("[data-font-scale]");
      expect(scaled?.getAttribute("data-font-scale")).toBe("1.25");
    }
    expect(screen.getByTestId("preview-file-content").getAttribute("data-font-scale")).toBe("1.25");
    expect(screen.getByTestId("preview-composer").closest("[data-font-scale]")).toBeNull();
    // A6：看板预览双品牌卡 + 文件预览复用 .md-body。
    expect(screen.getByTestId("preview-card-claude")).toBeTruthy();
    expect(screen.getByTestId("preview-card-zcode")).toBeTruthy();
    expect(screen.getByTestId("preview-file-content").className).toContain("md-body");
    expect(screen.getByTestId("preview-tool-summary").className).toContain("fold-row-minimal");
    const board = screen.getByLabelText("看板", { selector: "article" });
    const conversation = screen.getByLabelText("对话", { selector: "article" });
    const file = screen.getByLabelText("文件预览", { selector: "article" });
    expect(
      board.compareDocumentPosition(conversation) & Node.DOCUMENT_POSITION_FOLLOWING
    ).toBeTruthy();
    expect(
      conversation.compareDocumentPosition(file) & Node.DOCUMENT_POSITION_FOLLOWING
    ).toBeTruthy();
  });

  it("当前模式只显示一份底色控件；日夜切换保留各自底色", () => {
    render(<RemoteSettings onBack={vi.fn()} />);
    fireEvent.click(screen.getByTestId("theme-option-light"));
    fireEvent.click(screen.getByTestId("day-skin-option-lmist"));
    fireEvent.click(screen.getByTestId("theme-option-dark"));
    expect(screen.queryByTestId("day-skin-option-lmist")).toBeNull();
    fireEvent.click(screen.getByTestId("night-skin-option-ndeep"));
    fireEvent.click(screen.getByTestId("theme-option-light"));
    expect(screen.getByTestId("day-skin-option-lmist").getAttribute("aria-pressed")).toBe("true");
    fireEvent.click(screen.getByTestId("theme-option-dark"));
    expect(screen.getByTestId("night-skin-option-ndeep").getAttribute("aria-pressed")).toBe("true");
  });

  it("提示音与附件仍走原本地规则，不进入外观快照或保存载荷", () => {
    const fetchSpy = vi.fn();
    vi.stubGlobal("fetch", fetchSpy);
    render(<RemoteSettings onBack={vi.fn()} />);
    const sound = screen.getByTestId("sound-pref-toggle");
    const attachment = screen.getByTestId("attachment-pref-toggle");
    // A5：轨道开关只暴露 role="switch" + aria-checked，不保留 aria-pressed。
    for (const toggle of [sound, attachment]) {
      expect(toggle.getAttribute("role")).toBe("switch");
      expect(toggle.getAttribute("aria-checked")).toBe("true");
      expect(toggle.hasAttribute("aria-pressed")).toBe(false);
      expect(toggle.className).toContain("ui-switch");
      const track = toggle.querySelector(".ui-switch-track");
      expect(track).not.toBeNull();
      expect(track?.getAttribute("aria-hidden")).toBe("true");
      expect(track?.querySelector(".ui-switch-knob")).not.toBeNull();
    }
    fireEvent.click(screen.getByTestId("sound-pref-toggle"));
    fireEvent.click(screen.getByTestId("attachment-pref-toggle"));
    expect(screen.getByTestId("sound-pref-toggle").getAttribute("aria-checked")).toBe("false");
    expect(screen.getByTestId("attachment-pref-toggle").getAttribute("aria-checked")).toBe("false");
    expect(currentRemoteAppearance()).not.toHaveProperty("sound");
    expect(currentRemoteAppearance()).not.toHaveProperty("attachmentEntry");
    expect(fetchSpy).not.toHaveBeenCalled();
    expect(localStorage.length).toBeGreaterThan(0);
  });

  it("切换声音/附件不会把当前未保存外观草稿写入浏览器记录", () => {
    updateRemoteAppearance({ theme: "light", textSize: "large", uiScale: 125 });
    updateRemotePreferences({ sound: false, attachmentEntry: false });
    const record = JSON.parse(localStorage.getItem(remotePreferencesKey()) ?? "null") as Record<
      string,
      unknown
    >;
    expect(record).toMatchObject({
      theme: "dark",
      textSize: "standard",
      uiScale: 100,
      fontScale: 1,
      sound: false,
      attachmentEntry: false,
    });
    expect(JSON.stringify(record)).not.toContain('"textSize":"large"');
    expect(JSON.stringify(record)).not.toContain('"uiScale":125');
  });
});

describe("S5 启动读取纪律", () => {
  it("已打开页面无后台轮询；stop 中止在途核对", async () => {
    vi.useFakeTimers();
    const pending = deferred<typeof HOST_CONFIG & { hostId: string }>();
    let signal: AbortSignal | undefined;
    const fetchConfig = vi.fn((requestSignal?: AbortSignal) => {
      signal = requestSignal;
      return pending.promise;
    });
    const handle = startRemoteUiConfigSync({ fetchConfig, immediate: false });
    expect(vi.getTimerCount()).toBe(0);
    const request = handle.refresh();
    await vi.advanceTimersByTimeAsync(60_000);
    expect(fetchConfig).toHaveBeenCalledTimes(1);
    handle.stop();
    expect(signal?.aborted).toBe(true);
    pending.resolve({ ...HOST_CONFIG, hostId: "host-a" });
    expect(await request).toBe(false);
    vi.useRealTimers();
  });

  it("响应 hostId 不属于原主机时拒绝落地", async () => {
    const handle = startRemoteUiConfigSync({
      fetchConfig: async () => ({ ...HOST_CONFIG, hostId: "host-b" }),
      immediate: false,
    });
    expect(await handle.refresh()).toBe(false);
    expect(currentRemoteAppearance()).toEqual(DEFAULT_REMOTE_APPEARANCE);
    handle.stop();
  });

  it("revision 相同时才接收完整主机快照", () => {
    const revision = currentRemoteAppearanceState().revision;
    expect(receiveRemoteAppearance(HOST_CONFIG, revision)).toBe(true);
    expect(currentRemoteAppearance()).toEqual(HOST_CONFIG);
    expect(currentSavedRemoteAppearance()).toEqual(HOST_CONFIG);
  });
});
