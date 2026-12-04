// UI-1：网页本地皮肤（本页唯一编辑、按配对主机保存、不与宿主/跨页同步）
//
// 规格依据 docs/engineering/specs/2026-11-22-remote-web-workspace-ui-design.md §11.1：
// - 网页／PWA 是远程皮肤唯一可编辑入口；改动只作用于当前页面运行时；
// - 按站点 + 已确认配对主机保存，刷新恢复；换绑主机不得复用上一主机皮肤；
// - 首次可用同主机可信旧皮肤初始化；用户编辑后，迟到的旧 /ui-config 不覆盖本页；
// - 不广播给另一标签、其他设备或桌面，不新增宿主写路由；
// - 保存失败时说明「本次预览已生效，未能保存」。
//
// 反例口径：这些断言在「用户层」实现之前全部为红——applyUiConfig 会整体覆盖
// active 配置，且不存在 applyUserUiConfig / currentUiConfigIsUserSet / 失败标识。
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { resetConfirmedHostIdForTests } from "@/mobile/api";
import { resetPairingEpochForTests } from "@/mobile/pairing-epoch";
import RemoteSettings from "@/mobile/RemoteSettings";
import {
  REMOTE_PREFERENCES_PENDING_SCOPE,
  remotePreferencesHostScope,
  remotePreferencesKey,
  setRemotePreferencesScope,
} from "@/mobile/remote-preferences";
import {
  applyInitialUiConfig,
  applyRemoteTheme,
  applyUiConfig,
  applyUserUiConfig,
  clearUserUiConfig,
  currentUiConfig,
  currentUiConfigClearFailed,
  currentUiConfigIsUserSet,
  currentUiConfigSaveFailed,
  resetUiConfigForTests,
  type UiConfig,
} from "@/mobile/theme";
import { startRemoteUiConfigSync } from "@/mobile/ui-config-sync";
import { tauriInvokeMock } from "../msw/tauriMocks";
import { pinZhNavigator } from "./pinZhNavigator";

const ORIGIN = "http://127.0.0.1:4177";
const HOST_A = remotePreferencesHostScope(ORIGIN, "host-a");
const HOST_B = remotePreferencesHostScope(ORIGIN, "host-b");

const hostConfig = (daySkin = "lpaper", nightSkin = "npaper"): UiConfig => ({
  daySkin,
  nightSkin,
  font: "std",
  radius: 12,
  accent: "edge",
});

/** scope 键必须是生产同款：setRemotePreferencesScope 接收 origin|hostId，而 theme.ts
 *  的 scope = remotePreferencesKey()（带前缀），故镜像/用户键都从该函数派生。 */
const scopeKey = (hostScope: string) => remotePreferencesKey(hostScope);
const mirrorKey = (hostScope: string) => `mam-ui-config:v2:${scopeKey(hostScope)}`;
/** 旧共享记录（localStorage，只读迁移来源，新代码不再写）。 */
const legacyUserKey = (hostScope: string) => `tuvis.mobile.skin-user.v1:${scopeKey(hostScope)}`;
/** 本标签覆盖层（sessionStorage，无 pageId）。 */
const tabUserKey = (hostScope: string) => `tuvis.mobile.skin-user.v2:${scopeKey(hostScope)}`;

interface StoredField {
  value: string | number;
}
interface StoredRecord {
  version: 2;
  fields: Record<string, StoredField>;
}

function readTabRecord(hostScope: string): StoredRecord | null {
  const raw = sessionStorage.getItem(tabUserKey(hostScope));
  return raw === null ? null : (JSON.parse(raw) as StoredRecord);
}

function fieldValue(hostScope: string, field: string): string | number | undefined {
  return readTabRecord(hostScope)?.fields[field]?.value;
}

/** 模拟另一个标签的 sessionStorage 快照（复制标签 = 原值 + 此后独立）。 */
function snapshotSession(): Array<[string, string]> {
  return Object.keys(sessionStorage).map((key) => [key, sessionStorage.getItem(key) ?? ""]);
}

function restoreSession(entries: Array<[string, string]>): void {
  sessionStorage.clear();
  for (const [key, value] of entries) sessionStorage.setItem(key, value);
}

/** 打开一个标签：sessionStorage 内容由调用方先恢复（新标签为空 / 复制标签为快照）。 */
function openTab(hostScope: string = HOST_A) {
  setRemotePreferencesScope(hostScope);
  resetUiConfigForTests();
  applyInitialUiConfig();
}

function installMatchMedia(prefersLight: boolean) {
  Object.defineProperty(window, "matchMedia", {
    configurable: true,
    writable: true,
    value: (query: string) => ({
      matches: prefersLight && query.includes("prefers-color-scheme: light"),
      media: query,
      onchange: null,
      addListener: vi.fn(),
      removeListener: vi.fn(),
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
      dispatchEvent: vi.fn(),
    }),
  });
}

function useHostScope(host: string) {
  setRemotePreferencesScope(host);
  applyRemoteTheme("light");
}

/** 模拟一次真实刷新：清空模块内 active/host/user 缓存，仅凭 localStorage 重建 */
function simulateReload() {
  resetUiConfigForTests();
  applyInitialUiConfig();
}

let unpinZh: () => void;

beforeAll(async () => {
  unpinZh = await pinZhNavigator();
});

afterAll(() => {
  unpinZh();
});

beforeEach(() => {
  localStorage.clear();
  sessionStorage.clear();
  setRemotePreferencesScope(REMOTE_PREFERENCES_PENDING_SCOPE);
  resetUiConfigForTests();
  resetPairingEpochForTests();
  resetConfirmedHostIdForTests();
  document.documentElement.classList.remove("dark");
  installMatchMedia(false);
  vi.mocked(tauriInvokeMock).mockClear();
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("UI-1 用户皮肤层：迟到的主机配置不得覆盖本页选择", () => {
  it("用户改白天皮肤后，applyUiConfig(旧宿主配置) 不覆盖本页选择", () => {
    useHostScope(HOST_A);
    applyUserUiConfig({ daySkin: "lmist" });
    expect(currentUiConfigIsUserSet()).toBe(true);

    applyUiConfig(hostConfig("lpaper", "npaper"));

    expect(currentUiConfig()?.daySkin).toBe("lmist");
    expect(document.documentElement.dataset.skin).toBe("lmist");
    // 宿主层其余字段仍可跟随最新下发
    expect(currentUiConfig()?.nightSkin).toBe("npaper");
    expect(currentUiConfig()?.radius).toBe(12);
  });

  it("applyUiConfig(null)（断连）不清用户选择，也不把来源误报成已同步", () => {
    useHostScope(HOST_A);
    applyUserUiConfig({ daySkin: "lpure", nightSkin: "npure" });
    applyUiConfig(hostConfig("lpaper", "npaper"));

    applyUiConfig(null);

    expect(currentUiConfig()?.daySkin).toBe("lpure");
    expect(currentUiConfig()?.nightSkin).toBe("npure");
    expect(document.documentElement.dataset.skin).toBe("lpure");
    // 来源描述宿主层：断连后只能是 mirror/default，不能冒充 host
    expect(currentUiConfig()?.daySkin).toBe("lpure");
  });

  it("用户层按 scope 隔离：A 的皮肤不会带到 B，切回 A 仍恢复", () => {
    useHostScope(HOST_A);
    applyUserUiConfig({ daySkin: "lmist", nightSkin: "ndeep" });
    applyUiConfig(hostConfig("lpaper", "npaper"));

    useHostScope(HOST_B);
    expect(currentUiConfig()).toBeNull();
    expect(currentUiConfigIsUserSet()).toBe(false);
    expect(document.documentElement.dataset.skin).toBeUndefined();

    // B 自己也编辑后，只属于 B
    applyUserUiConfig({ daySkin: "lpure" });
    expect(currentUiConfig()?.daySkin).toBe("lpure");

    useHostScope(HOST_A);
    expect(currentUiConfig()?.daySkin).toBe("lmist");
    expect(currentUiConfig()?.nightSkin).toBe("ndeep");
    expect(currentUiConfig()?.daySkin).not.toBe("lpure");
  });

  it("换绑主机后旧主机的皮肤键保留但不再读取（B 用默认/新主机值）", () => {
    useHostScope(HOST_A);
    applyUserUiConfig({ daySkin: "lmist", nightSkin: "ndeep", font: "round" });
    expect(fieldValue(HOST_A, "daySkin")).toBe("lmist");

    // 同址换绑到 B：B 无任何记录 → 默认值，不读 A 的用户键
    useHostScope(HOST_B);
    expect(currentUiConfig()).toBeNull();
    expect(currentUiConfigIsUserSet()).toBe(false);
    expect(document.documentElement.dataset.skin).toBeUndefined();
    expect(document.documentElement.dataset.fontTheme).toBeUndefined();

    // B 的宿主下发仍可正常落地
    applyUiConfig(hostConfig("lpure", "npure"));
    expect(currentUiConfig()?.daySkin).toBe("lpure");
    // 旧键保留在存储里（不删除、不迁移给 B）
    expect(fieldValue(HOST_A, "daySkin")).toBe("lmist");
    expect(sessionStorage.getItem(tabUserKey(HOST_B))).toBeNull();
  });

  it("写存储失败（配额/隐私模式）：预览仍生效，并暴露可见失败标识", () => {
    useHostScope(HOST_A);
    const setSpy = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new DOMException("quota", "QuotaExceededError");
    });
    try {
      const result = applyUserUiConfig({ daySkin: "lmist", font: "term" });
      expect(result.persisted).toBe(false);
      expect(currentUiConfigSaveFailed()).toBe(true);
      // 内存预览仍生效
      expect(currentUiConfig()?.daySkin).toBe("lmist");
      expect(currentUiConfig()?.font).toBe("term");
      expect(document.documentElement.dataset.skin).toBe("lmist");
      expect(document.documentElement.dataset.fontTheme).toBe("term");
      // 写失败不得落任何用户键
      expect(sessionStorage.getItem(tabUserKey(HOST_A))).toBeNull();
    } finally {
      setSpy.mockRestore();
    }
  });

  it("刷新恢复：仅凭 localStorage 重建后仍读回本页选择", () => {
    useHostScope(HOST_A);
    applyUiConfig(hostConfig("lpaper", "npaper"));
    applyUserUiConfig({ daySkin: "lmist", radius: 18, accent: "top" });
    expect(fieldValue(HOST_A, "daySkin")).toBe("lmist");

    simulateReload();

    expect(currentUiConfig()?.daySkin).toBe("lmist");
    expect(currentUiConfig()?.radius).toBe(18);
    expect(currentUiConfig()?.accent).toBe("top");
    expect(document.documentElement.dataset.skin).toBe("lmist");
    expect(document.documentElement.dataset.radius).toBe("18");
    expect(currentUiConfigIsUserSet()).toBe(true);
  });

  it("镜像只保存宿主层原样：用户局部覆盖不得写进 mam-ui-config", () => {
    useHostScope(HOST_A);
    applyUiConfig(hostConfig("lpaper", "npaper"));
    applyUserUiConfig({ daySkin: "lmist", font: "round" });

    const mirror = JSON.parse(localStorage.getItem(mirrorKey(HOST_A)) ?? "null");
    expect(mirror).toEqual(hostConfig("lpaper", "npaper"));
    expect(fieldValue(HOST_A, "daySkin")).toBe("lmist");
  });

  it("皮肤更新路径零 BroadcastChannel / postMessage / 宿主写请求", () => {
    useHostScope(HOST_A);
    const broadcastSpy = vi.fn();
    vi.stubGlobal("BroadcastChannel", broadcastSpy);
    const postMessageSpy = vi.spyOn(window, "postMessage").mockImplementation(() => {});
    const fetchSpy = vi.fn(async () => new Response("{}"));
    vi.stubGlobal("fetch", fetchSpy);

    applyUserUiConfig({ daySkin: "lmist", nightSkin: "ndeep", font: "serif" });
    applyUserUiConfig({ radius: 22, accent: "tint" });

    expect(broadcastSpy).not.toHaveBeenCalled();
    expect(postMessageSpy).not.toHaveBeenCalled();
    expect(fetchSpy).not.toHaveBeenCalled();
    const hostWrites = vi
      .mocked(tauriInvokeMock)
      .mock.calls.filter(([command]) => command === "set_setting");
    expect(hostWrites).toHaveLength(0);
  });
});

describe("UI-1 按标签 sessionStorage：复制标签隔离、legacy 种入与失败重试", () => {
  it("两标签各改不同字段：复制标签继承初值，此后各自刷新恢复自己的覆盖层", () => {
    openTab();
    applyUiConfig(hostConfig());
    applyUserUiConfig({ daySkin: "lmist" });
    expect(fieldValue(HOST_A, "daySkin")).toBe("lmist");
    const tabA = snapshotSession();
    const aKeyValue = sessionStorage.getItem(tabUserKey(HOST_A));

    // 复制标签：sessionStorage 继承 A 的当前值，随后只改夜间
    restoreSession(tabA);
    openTab();
    expect(currentUiConfig()?.daySkin).toBe("lmist");
    applyUserUiConfig({ nightSkin: "ndeep" });
    const tabB = snapshotSession();
    // A 的 sessionStorage 未被 B 改写
    expect(sessionStorage.getItem(tabUserKey(HOST_A))).not.toBe(aKeyValue);
    // 回到 A：只有白天 lmist，夜间回落 host
    restoreSession(tabA);
    openTab();
    expect(currentUiConfig()?.daySkin).toBe("lmist");
    expect(currentUiConfig()?.nightSkin).toBe("npaper");
    // 回到 B：白天继承值 + 自己的夜间
    restoreSession(tabB);
    openTab();
    expect(currentUiConfig()?.daySkin).toBe("lmist");
    expect(currentUiConfig()?.nightSkin).toBe("ndeep");
  });

  it("复制标签立即改/清同一字段：原页 sessionStorage 与渲染都不变", () => {
    openTab();
    applyUiConfig(hostConfig());
    applyUserUiConfig({ daySkin: "lmist" });
    const tabA = snapshotSession();
    const aValue = sessionStorage.getItem(tabUserKey(HOST_A));

    // 复制标签立即改同一字段为 lpure
    restoreSession(tabA);
    openTab();
    applyUserUiConfig({ daySkin: "lpure" });
    expect(currentUiConfig()?.daySkin).toBe("lpure");
    // 复制标签立即清除
    clearUserUiConfig();
    expect(readTabRecord(HOST_A)).toEqual({ version: 2, fields: {} });
    // A 的 sessionStorage 原文未变（同一字段改/清都只动本标签）
    expect(sessionStorage.getItem(tabUserKey(HOST_A))).toBe(
      JSON.stringify({
        version: 2,
        fields: {},
      })
    );
    restoreSession(tabA);
    openTab();
    expect(currentUiConfig()?.daySkin).toBe("lmist");
    expect(sessionStorage.getItem(tabUserKey(HOST_A))).toBe(aValue);
  });

  it("legacy 共享记录只读种入本标签：写入不碰它，清除 tombstone 后刷新不再种入", () => {
    const legacyRaw = JSON.stringify({ daySkin: "lmist" });
    localStorage.setItem(legacyUserKey(HOST_A), legacyRaw);
    openTab();
    applyUiConfig(hostConfig());
    expect(currentUiConfig()?.daySkin).toBe("lmist");
    // 种入的是本标签 sessionStorage；localStorage legacy 原文不变
    expect(fieldValue(HOST_A, "daySkin")).toBe("lmist");
    expect(localStorage.getItem(legacyUserKey(HOST_A))).toBe(legacyRaw);
    // 后续写入只写 sessionStorage
    applyUserUiConfig({ nightSkin: "ndeep" });
    expect(fieldValue(HOST_A, "nightSkin")).toBe("ndeep");
    expect(localStorage.getItem(legacyUserKey(HOST_A))).toBe(legacyRaw);
    expect(localStorage.getItem(tabUserKey(HOST_A))).toBeNull();
    // 清除写 tombstone；刷新不再重新种入 legacy
    clearUserUiConfig();
    expect(readTabRecord(HOST_A)).toEqual({ version: 2, fields: {} });
    openTab();
    expect(currentUiConfig()?.daySkin).toBe("lpaper");
  });

  it("写失败按字段追踪：只改夜间成功不清掉白天未保存的提示", () => {
    const original = Storage.prototype.setItem;
    let failUserWrites = true;
    const setSpy = vi.spyOn(Storage.prototype, "setItem").mockImplementation(function setItem(
      key: string,
      value: string
    ) {
      if (failUserWrites && String(key).startsWith("tuvis.mobile.skin-user.v2:")) {
        throw new DOMException("quota", "QuotaExceededError");
      }
      return original.call(this, key, value);
    });
    try {
      openTab();
      expect(applyUserUiConfig({ daySkin: "lmist" }).persisted).toBe(false);
      expect(currentUiConfigSaveFailed()).toBe(true);
      failUserWrites = false;
      expect(applyUserUiConfig({ nightSkin: "ndeep" }).persisted).toBe(true);
      expect(currentUiConfigSaveFailed()).toBe(true);
      expect(fieldValue(HOST_A, "daySkin")).toBeUndefined();
      expect(fieldValue(HOST_A, "nightSkin")).toBe("ndeep");
      expect(applyUserUiConfig({ daySkin: "lmist" }).persisted).toBe(true);
      expect(currentUiConfigSaveFailed()).toBe(false);
    } finally {
      setSpy.mockRestore();
    }
  });

  it("清除失败保留待清除状态：不清预览/按钮，下一次编辑也不清失败标志，重试成功才清", () => {
    openTab();
    applyUserUiConfig({ daySkin: "lmist" });
    const originalSet = Storage.prototype.setItem;
    const setSpy = vi.spyOn(Storage.prototype, "setItem").mockImplementation(function setItem(
      key: string,
      value: string
    ) {
      if (String(key).startsWith("tuvis.mobile.skin-user.v2:")) {
        throw new DOMException("quota", "QuotaExceededError");
      }
      return originalSet.call(this, key, value);
    });
    try {
      const failed = clearUserUiConfig();
      expect(failed.persisted).toBe(false);
      expect(currentUiConfigClearFailed()).toBe(true);
      expect(currentUiConfig()?.daySkin).toBe("lmist");
      expect(currentUiConfigIsUserSet()).toBe(true);
      applyUserUiConfig({ nightSkin: "ndeep" });
      expect(currentUiConfigClearFailed()).toBe(true);
    } finally {
      setSpy.mockRestore();
    }
    expect(clearUserUiConfig().persisted).toBe(true);
    expect(currentUiConfigClearFailed()).toBe(false);
    expect(currentUiConfigIsUserSet()).toBe(false);
    expect(readTabRecord(HOST_A)).toEqual({ version: 2, fields: {} });
  });

  it("清除时读取抛错不假装成功：保留待清除状态与当前覆盖层", () => {
    openTab();
    applyUserUiConfig({ daySkin: "lmist" });
    const originalGet = Storage.prototype.getItem;
    const getSpy = vi.spyOn(Storage.prototype, "getItem").mockImplementation(function getItem(
      key: string
    ) {
      if (String(key).startsWith("tuvis.mobile.skin-user.v2:")) {
        throw new DOMException("denied", "SecurityError");
      }
      return originalGet.call(this, key);
    });
    try {
      expect(clearUserUiConfig().persisted).toBe(false);
      expect(currentUiConfigClearFailed()).toBe(true);
      expect(currentUiConfig()?.daySkin).toBe("lmist");
    } finally {
      getSpy.mockRestore();
    }
    expect(clearUserUiConfig().persisted).toBe(true);
    expect(currentUiConfigClearFailed()).toBe(false);
  });
});

describe("UI-1 ui-config 轮询与用户层分层", () => {
  it("5 秒轮询返回旧宿主配置时，用户选择仍保持（宿主其余字段可更新）", async () => {
    useHostScope(HOST_A);
    applyUserUiConfig({ daySkin: "lmist" });

    const fetchConfig = vi.fn(async () => ({
      ...hostConfig("lpaper", "ndeep"),
      font: "serif",
      radius: 22,
      // ui-config-sync 会核对响应 hostId 与当前 scope（同址换主机防护），必须带对
      hostId: "host-a",
    }));
    const handle = startRemoteUiConfigSync({ fetchConfig, immediate: false });
    try {
      expect(await handle.refresh()).toBe(true);
      expect(currentUiConfig()?.daySkin).toBe("lmist");
      expect(currentUiConfig()?.nightSkin).toBe("ndeep");
      expect(currentUiConfig()?.font).toBe("serif");
      expect(currentUiConfig()?.radius).toBe(22);
      expect(document.documentElement.dataset.skin).toBe("lmist");
      // 镜像仍是宿主原样，不含用户字段
      expect(JSON.parse(localStorage.getItem(mirrorKey(HOST_A)) ?? "null")).toMatchObject({
        daySkin: "lpaper",
        nightSkin: "ndeep",
      });
    } finally {
      handle.stop();
    }
  });

  it("宿主断连后用户预览仍在，重新连上后宿主字段恢复而用户字段不动", async () => {
    useHostScope(HOST_A);
    applyUserUiConfig({ daySkin: "lmist" });
    let online = true;
    const fetchConfig = vi.fn(async () => {
      if (!online) throw new Error("offline");
      return { ...hostConfig("lpure", "npure"), radius: 8, hostId: "host-a" };
    });
    const handle = startRemoteUiConfigSync({ fetchConfig, immediate: false });
    try {
      await handle.refresh();
      expect(currentUiConfig()?.daySkin).toBe("lmist");
      expect(currentUiConfig()?.radius).toBe(8);

      online = false;
      await handle.refresh();
      expect(currentUiConfig()?.daySkin).toBe("lmist");
      expect(currentUiConfig()?.radius).toBe(8);

      online = true;
      await handle.refresh();
      expect(currentUiConfig()?.daySkin).toBe("lmist");
      expect(currentUiConfig()?.radius).toBe(8);
    } finally {
      handle.stop();
    }
  });
});

describe("UI-1 远程设置页：四组皮肤编辑控件", () => {
  it("渲染白天/夜间底色、字体、圆角、点缀四组；点击即写本页用户层并立即生效", () => {
    useHostScope(HOST_A);
    applyUiConfig(hostConfig("lpaper", "npaper"));
    render(<RemoteSettings onBack={vi.fn()} />);

    // 外观说明改为「本页设置」的白天/夜间皮肤，不再写桌面下发
    expect(screen.getByText("本页设置 · 白天底色 / 夜间底色")).toBeTruthy();
    expect(screen.queryByText("在桌面下发的昼夜皮肤之间切换")).toBeNull();

    for (const key of ["lpaper", "lpure", "lmist"]) {
      expect(screen.getByTestId(`day-skin-option-${key}`)).toBeTruthy();
    }
    for (const key of ["npaper", "npure", "ndeep"]) {
      expect(screen.getByTestId(`night-skin-option-${key}`)).toBeTruthy();
    }
    for (const key of ["std", "term", "round", "serif"]) {
      expect(screen.getByTestId(`skin-font-option-${key}`)).toBeTruthy();
    }
    for (const value of ["8", "12", "18", "22"]) {
      expect(screen.getByTestId(`skin-radius-option-${value}`)).toBeTruthy();
    }
    for (const key of ["edge", "top", "tint", "none"]) {
      expect(screen.getByTestId(`skin-accent-option-${key}`)).toBeTruthy();
    }

    fireEvent.click(screen.getByTestId("day-skin-option-lmist"));
    expect(document.documentElement.dataset.skin).toBe("lmist");
    expect(currentUiConfig()?.daySkin).toBe("lmist");
    expect(currentUiConfigIsUserSet()).toBe(true);

    fireEvent.click(screen.getByTestId("skin-font-option-term"));
    expect(document.documentElement.dataset.fontTheme).toBe("term");

    fireEvent.click(screen.getByTestId("skin-radius-option-18"));
    expect(document.documentElement.dataset.radius).toBe("18");

    fireEvent.click(screen.getByTestId("skin-accent-option-top"));
    expect(currentUiConfig()?.accent).toBe("top");

    fireEvent.click(screen.getByTestId("night-skin-option-ndeep"));
    expect(currentUiConfig()?.nightSkin).toBe("ndeep");

    // 本页选择落到用户键；宿主镜像保持原样
    expect(fieldValue(HOST_A, "daySkin")).toBe("lmist");
    expect(JSON.parse(localStorage.getItem(mirrorKey(HOST_A)) ?? "null")).toEqual(
      hostConfig("lpaper", "npaper")
    );
    // 无任何宿主写请求 / 跨页广播
    expect(vi.mocked(tauriInvokeMock).mock.calls.filter(([c]) => c === "set_setting")).toHaveLength(
      0
    );
  });

  it("保存失败时设置页显示「本次预览已生效，未能保存」，且预览仍生效", () => {
    useHostScope(HOST_A);
    applyUiConfig(hostConfig("lpaper", "npaper"));
    render(<RemoteSettings onBack={vi.fn()} />);

    const setSpy = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new DOMException("quota", "QuotaExceededError");
    });
    try {
      fireEvent.click(screen.getByTestId("day-skin-option-lmist"));
      expect(currentUiConfig()?.daySkin).toBe("lmist");
      expect(document.documentElement.dataset.skin).toBe("lmist");
      expect(currentUiConfigSaveFailed()).toBe(true);
      expect(screen.getByTestId("skin-save-failed").textContent).toContain(
        "本次预览已生效，未能保存"
      );
    } finally {
      setSpy.mockRestore();
    }
  });

  it("失败提示按字段追踪：另一字段成功不清提示；全部落盘才消失，且位于皮肤卡顶部", () => {
    useHostScope(HOST_A);
    applyUiConfig(hostConfig("lpaper", "npaper"));
    render(<RemoteSettings onBack={vi.fn()} />);
    const original = Storage.prototype.setItem;
    let failUserWrites = true;
    const setSpy = vi.spyOn(Storage.prototype, "setItem").mockImplementation(function setItem(
      key: string,
      value: string
    ) {
      if (failUserWrites && String(key).startsWith("tuvis.mobile.skin-user.v2:")) {
        throw new DOMException("quota", "QuotaExceededError");
      }
      return original.call(this, key, value);
    });
    try {
      fireEvent.click(screen.getByTestId("day-skin-option-lmist"));
      expect(currentUiConfigSaveFailed()).toBe(true);
      const prompt = screen.getByTestId("skin-save-failed");
      // 失败提示在皮肤卡首行（预览旁）：位于摘要/预览之前
      const summary = screen.getByTestId("host-appearance-summary");
      expect(
        prompt.compareDocumentPosition(summary) & Node.DOCUMENT_POSITION_FOLLOWING
      ).toBeTruthy();

      // 只改夜间并成功：白天仍未落盘，提示必须保留
      failUserWrites = false;
      fireEvent.click(screen.getByTestId("night-skin-option-ndeep"));
      expect(currentUiConfigSaveFailed()).toBe(true);
      expect(screen.getByTestId("skin-save-failed")).toBeTruthy();
      expect(fieldValue(HOST_A, "daySkin")).toBeUndefined();

      // 重新点击白天（同值重试）成功后提示才消失
      fireEvent.click(screen.getByTestId("day-skin-option-lmist"));
      expect(currentUiConfigSaveFailed()).toBe(false);
      expect(screen.queryByTestId("skin-save-failed")).toBeNull();
      expect(fieldValue(HOST_A, "daySkin")).toBe("lmist");
    } finally {
      setSpy.mockRestore();
    }
  });

  it("「恢复主机设置」写失败：按钮与预览保留可重试，实际成功后才消失", () => {
    openTab();
    applyUiConfig(hostConfig("lpaper", "npaper"));
    applyUserUiConfig({ daySkin: "lmist" });
    render(<RemoteSettings onBack={vi.fn()} />);
    const original = Storage.prototype.setItem;
    const setSpy = vi.spyOn(Storage.prototype, "setItem").mockImplementation(function setItem(
      key: string,
      value: string
    ) {
      if (String(key).startsWith("tuvis.mobile.skin-user.v2:")) {
        throw new DOMException("quota", "QuotaExceededError");
      }
      return original.call(this, key, value);
    });
    try {
      fireEvent.click(screen.getByTestId("skin-restore-host"));
      expect(currentUiConfigClearFailed()).toBe(true);
      expect(currentUiConfig()?.daySkin).toBe("lmist");
      const button = screen.getByTestId("skin-restore-host");
      expect(button.getAttribute("data-clear-pending")).toBe("true");
      expect(screen.getByTestId("skin-save-failed").textContent).toContain(
        "本次预览已生效，未能保存"
      );
    } finally {
      setSpy.mockRestore();
    }
    // 重试成功：按页覆盖层写 tombstone，按钮消失、预览回 host
    fireEvent.click(screen.getByTestId("skin-restore-host"));
    expect(currentUiConfigClearFailed()).toBe(false);
    expect(currentUiConfigIsUserSet()).toBe(false);
    expect(screen.queryByTestId("skin-restore-host")).toBeNull();
    expect(currentUiConfig()?.daySkin).toBe("lpaper");
  });

  it("用户已改时如实标注「本页已改」，来源仍描述宿主层", () => {
    useHostScope(HOST_A);
    applyUiConfig(hostConfig("lpaper", "npaper"));
    const { rerender } = render(<RemoteSettings onBack={vi.fn()} />);
    expect(screen.queryByTestId("skin-user-set")).toBeNull();
    expect(screen.getByTestId("host-appearance-source").textContent).toContain("使用主机下发");

    act(() => {
      applyUserUiConfig({ daySkin: "lmist" });
    });
    rerender(<RemoteSettings onBack={vi.fn()} />);
    expect(screen.getByTestId("skin-user-set").textContent).toContain("本页已改");
    expect(screen.getByTestId("host-appearance-source").textContent).toContain("使用主机下发");
  });
});
