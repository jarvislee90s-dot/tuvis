// S5 明确替代旧「浏览器/标签页皮肤持久化」：保留同域兼容入口的安全回归。
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { remotePreferencesHostScope, setRemotePreferencesScope } from "@/mobile/remote-preferences";
import {
  DEFAULT_UI_CONFIG,
  applyRemoteTheme,
  applyUiConfig,
  applyUserUiConfig,
  clearUserUiConfig,
  currentAccent,
  currentUiConfig,
  currentUiConfigIsUserSet,
  currentUiConfigSource,
  resetUiConfigForTests,
  type UiConfig,
} from "@/mobile/theme";

const HOST_A = remotePreferencesHostScope("http://127.0.0.1:4177", "host-a");
const HOST_B = remotePreferencesHostScope("http://127.0.0.1:4177", "host-b");
const hostConfig = (daySkin = "lpaper", nightSkin = "npaper"): UiConfig => ({
  daySkin,
  nightSkin,
  font: "std",
  radius: 12,
  accent: "edge",
});

beforeEach(() => {
  localStorage.clear();
  sessionStorage.clear();
  resetUiConfigForTests();
  setRemotePreferencesScope(HOST_A);
  Object.defineProperty(window, "matchMedia", {
    configurable: true,
    writable: true,
    value: (query: string) => ({
      matches: query.includes("prefers-color-scheme: light"),
      media: query,
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
      addListener: vi.fn(),
      removeListener: vi.fn(),
      dispatchEvent: vi.fn(),
    }),
  });
  applyRemoteTheme("light");
});

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("S5 皮肤草稿兼容入口", () => {
  it("编辑立即生效，但不写 localStorage/sessionStorage，不发网络或广播", () => {
    const fetchSpy = vi.fn();
    const broadcast = vi.fn();
    vi.stubGlobal("fetch", fetchSpy);
    vi.stubGlobal("BroadcastChannel", broadcast);
    applyUserUiConfig({ daySkin: "lmist", font: "round" });
    expect(currentUiConfig()).toMatchObject({ daySkin: "lmist", font: "round" });
    expect(document.documentElement.dataset.skin).toBe("lmist");
    expect(localStorage.length).toBe(0);
    expect(sessionStorage.length).toBe(0);
    expect(fetchSpy).not.toHaveBeenCalled();
    expect(broadcast).not.toHaveBeenCalled();
  });

  it("编辑后的旧宿主读回不覆盖草稿；断连也不清草稿或冒充已同步", () => {
    applyUserUiConfig({ daySkin: "lmist", nightSkin: "ndeep" });
    applyUiConfig(hostConfig("lpure", "npure"));
    expect(currentUiConfig()).toMatchObject({ daySkin: "lmist", nightSkin: "ndeep" });
    applyUiConfig(null);
    expect(currentUiConfig()).toMatchObject({ daySkin: "lmist", nightSkin: "ndeep" });
    expect(currentUiConfigSource()).not.toBe("host");
  });

  it("未编辑时宿主初值可接收；来源在断连后如实降级", () => {
    applyUiConfig(hostConfig("lpure", "npure"));
    expect(currentUiConfigSource()).toBe("host");
    expect(currentUiConfig()).toMatchObject({ daySkin: "lpure", nightSkin: "npure" });
    applyUiConfig(null);
    expect(currentUiConfigSource()).toBe("mirror");
    expect(currentUiConfig()).toMatchObject({ daySkin: "lpure", nightSkin: "npure" });
  });

  it("换主机同时丢弃旧草稿与已存基线，不读旧浏览器槽位", () => {
    applyUserUiConfig({ daySkin: "lmist", nightSkin: "ndeep", font: "round" });
    setRemotePreferencesScope(HOST_B);
    expect(currentUiConfig()).toEqual(DEFAULT_UI_CONFIG);
    expect(currentUiConfigIsUserSet()).toBe(false);
    expect(document.documentElement.dataset.skin).toBe("lpaper");
    setRemotePreferencesScope(HOST_A);
    expect(currentUiConfig()).toEqual(DEFAULT_UI_CONFIG);
  });

  it("页面重置等价刷新：未保存草稿消失，旧浏览器键不被恢复", () => {
    localStorage.setItem("mam-ui-config", JSON.stringify(hostConfig("lpure", "npure")));
    sessionStorage.setItem(
      "tuvis.mobile.skin-user.v2:any",
      '{"fields":{"daySkin":{"value":"lmist"}}}'
    );
    applyUserUiConfig({ daySkin: "lmist", radius: 22, accent: "top" });
    resetUiConfigForTests();
    expect(currentUiConfig()).toEqual(DEFAULT_UI_CONFIG);
    expect(currentUiConfigIsUserSet()).toBe(false);
  });

  it("清除本页皮肤草稿只回退到已存基线，不产生持久化写入", () => {
    applyUiConfig(hostConfig("lpure", "npure"));
    applyUserUiConfig({ daySkin: "lmist", accent: "tint" });
    expect(currentAccent()).toBe("tint");
    clearUserUiConfig();
    expect(currentUiConfig()).toMatchObject({ daySkin: "lpure", accent: "edge" });
    expect(localStorage.length).toBe(0);
    expect(sessionStorage.length).toBe(0);
  });

  it("非法皮肤补丁不进入 DOM 或草稿", () => {
    applyUserUiConfig({ daySkin: "not-a-skin", radius: 500 });
    expect(currentUiConfig()).toEqual(DEFAULT_UI_CONFIG);
    expect(document.documentElement.dataset.skin).toBe("lpaper");
  });
});
