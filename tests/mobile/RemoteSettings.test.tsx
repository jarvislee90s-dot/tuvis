// T07：独立远程设置与桌面皮肤归属（先于实现落盘的红灯）。
//
// 规格依据 docs/engineering/specs/2026-11-22-remote-web-workspace-ui-design.md
// §3.3 / §11，以及 task-7-brief.md：
// - 本地偏好为一版式记录 { version:1, theme, fontScale, sound }，按配对 origin 隔离；
//   旧 tuvis-theme / mam-mobile-sound 迁移为初值，新记录写入后成为权威；
// - 设置页是工作区内的独立页面层：打开/关闭不卸载 Board/SessionDetail，
//   返回后会话、草稿、滚动、筛选与预览目标原样保留；
// - 手机上的三项可写控件只写本地偏好，绝不写桌面 remote_ui_config；
// - 「远程端皮肤」（UI-1 起）是网页唯一编辑入口：四组控件写本页用户层，
//   来源如实表达（使用主机下发 / 使用最近收到的设置 / 使用默认皮肤），断连不冒充已同步；
// - 设置字号与详情页快捷字号共用同一偏好。
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import App from "@/mobile/App";
import { resetConfirmedHostIdForTests } from "@/mobile/api";
import { resetPairingEpochForTests } from "@/mobile/pairing-epoch";
import RemoteSettings from "@/mobile/RemoteSettings";
import {
  applyInitialTheme,
  applyInitialUiConfig,
  applyUiConfig,
  currentUiConfigSource,
  resetUiConfigForTests,
} from "@/mobile/theme";
import {
  currentRemotePreferences,
  remotePreferencesKey,
  setRemotePreferencesScope,
  updateRemotePreferences,
} from "@/mobile/remote-preferences";
import { SKIN_SWATCHES } from "@/mobile/skin-swatches";
import type { Session, SessionsResponse } from "@/types/session";
import { tauriInvokeMock } from "../msw/tauriMocks";
import { MockEventSource } from "./eventSourceMock";
import { pinZhNavigator } from "./pinZhNavigator";

let unpinZh: () => void;

beforeAll(async () => {
  unpinZh = await pinZhNavigator();
});

afterAll(() => {
  unpinZh();
});

/** 系统偏好 shim：默认非浅色（默认主题 dark），需要浅色初值的用例显式 install(true)。 */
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

beforeEach(() => {
  localStorage.clear();
  // 每次重设 scope 也会清掉模块内偏好快照（生产 scope = window.location.origin）
  setRemotePreferencesScope("https://scope-a.example");
  resetUiConfigForTests();
  document.documentElement.classList.remove("dark");
  installMatchMedia(false);
  // 镜像生产挂载序：main.tsx 在 React 挂载前应用初始主题（DOM 类与偏好初值一致）
  applyInitialTheme();
  MockEventSource.reset();
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

// ============================================================
// 本地偏好记录：scope / 迁移 / 损坏与不可用存储
// ============================================================

describe("T07 远程本地偏好记录", () => {
  it("已有 tuvis-theme / mam-mobile-sound 迁移为初值；首次写入后新记录为权威", () => {
    localStorage.setItem("tuvis-theme", "light");
    localStorage.setItem("mam-mobile-sound", "off");

    expect(currentRemotePreferences()).toEqual({
      version: 1,
      theme: "light",
      textSize: "standard",
      uiScale: 100,
      fontScale: 1,
      sound: false,
      attachmentEntry: true,
    });

    // 首次写入落成完整记录（含迁移来的另外两项）
    updateRemotePreferences({ fontScale: 1.25 });
    expect(JSON.parse(localStorage.getItem(remotePreferencesKey()) ?? "null")).toEqual({
      version: 1,
      theme: "light",
      textSize: "large",
      uiScale: 100,
      fontScale: 1.25,
      sound: false,
      attachmentEntry: true,
    });

    // 新记录存在后，旧 key 的外部变化不再影响读取（权威性锁定）
    localStorage.setItem("tuvis-theme", "dark");
    localStorage.setItem("mam-mobile-sound", "on");
    expect(currentRemotePreferences()).toEqual({
      version: 1,
      theme: "light",
      textSize: "large",
      uiScale: 100,
      fontScale: 1.25,
      sound: false,
      attachmentEntry: true,
    });
  });

  it("首次写入任意字段即归属当前 scope：仅改字号也不让下一主机继承旧值", () => {
    localStorage.setItem("tuvis-theme", "light");
    localStorage.setItem("mam-mobile-sound", "off");
    // 首次动作只改字号（不碰 theme/sound）
    updateRemotePreferences({ fontScale: 1.25 });
    expect(JSON.parse(localStorage.getItem(remotePreferencesKey()) ?? "null")).toEqual({
      version: 1,
      theme: "light",
      textSize: "large",
      uiScale: 100,
      fontScale: 1.25,
      sound: false,
      attachmentEntry: true,
    });

    setRemotePreferencesScope("https://host-b.example");
    // 另一主机：旧 key 已被 A 认领，不得把 light/off 迁移过来
    expect(currentRemotePreferences()).toEqual({
      version: 1,
      theme: "dark",
      textSize: "standard",
      uiScale: 100,
      fontScale: 1,
      sound: true,
      attachmentEntry: true,
    });

    setRemotePreferencesScope("https://scope-a.example");
    expect(currentRemotePreferences()).toMatchObject({
      theme: "light",
      fontScale: 1.25,
      sound: false,
      attachmentEntry: true,
    });
  });

  it("按配对 origin 隔离：不同 scope 永不共享值，切回原 scope 仍读原记录", () => {
    setRemotePreferencesScope("https://host-a.example");
    updateRemotePreferences({ theme: "light", fontScale: 1.25, sound: false });

    setRemotePreferencesScope("https://host-b.example");
    expect(currentRemotePreferences()).toEqual({
      version: 1,
      theme: "dark",
      textSize: "standard",
      uiScale: 100,
      fontScale: 1,
      sound: true,
      attachmentEntry: true,
    });
    updateRemotePreferences({ theme: "dark", fontScale: 0.5, sound: true });

    expect(remotePreferencesKey("https://host-a.example")).not.toBe(
      remotePreferencesKey("https://host-b.example")
    );
    expect(localStorage.getItem(remotePreferencesKey("https://host-a.example"))).toContain(
      '"fontScale":1.25'
    );
    expect(localStorage.getItem(remotePreferencesKey("https://host-b.example"))).toContain(
      '"fontScale":0.5'
    );

    setRemotePreferencesScope("https://host-a.example");
    expect(currentRemotePreferences().fontScale).toBe(1.25);
    expect(currentRemotePreferences().sound).toBe(false);
  });

  it("损坏记录回退默认值；读取/写入抛错（隐私模式）不崩，本次会话内仍可更新", () => {
    localStorage.setItem(remotePreferencesKey(), "{not-json");
    expect(() => currentRemotePreferences()).not.toThrow();
    expect(currentRemotePreferences()).toEqual({
      version: 1,
      theme: "dark",
      textSize: "standard",
      uiScale: 100,
      fontScale: 1,
      sound: true,
      attachmentEntry: true,
    });

    const getSpy = vi.spyOn(Storage.prototype, "getItem").mockImplementation(() => {
      throw new Error("SecurityError");
    });
    const setSpy = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new Error("QuotaExceededError");
    });
    try {
      expect(() => currentRemotePreferences()).not.toThrow();
      expect(currentRemotePreferences().sound).toBe(true);
      expect(() => updateRemotePreferences({ fontScale: 1.25 })).not.toThrow();
      // 写失败但内存态已更新：本次会话内设置页仍能显示并生效
      expect(currentRemotePreferences().fontScale).toBe(1.25);
    } finally {
      getSpy.mockRestore();
      setSpy.mockRestore();
    }
  });
});

// ============================================================
// 设置页：本地卡片即时生效 + 桌面摘要只读 + 来源如实
// ============================================================

describe("T07 远程设置页：本地三项与远程端皮肤摘要", () => {
  const CONFIG = {
    daySkin: "lmist",
    nightSkin: "ndeep",
    font: "round",
    radius: 18,
    accent: "top",
  };

  it("桌面初始昼夜皮肤、字体/圆角/点缀与当前 UiConfig 一致；来源=使用主机下发", () => {
    applyUiConfig(CONFIG);
    updateRemotePreferences({ theme: "light" });
    render(<RemoteSettings onBack={vi.fn()} />);

    // 两组标题与写入范围明示（UI-1：皮肤卡从只读摘要改为本页编辑入口）
    expect(screen.getByText("外观与阅读")).toBeTruthy();
    expect(screen.getByText("仅此浏览器")).toBeTruthy();
    expect(screen.getByText("远程端皮肤")).toBeTruthy();
    expect(screen.getByText("本页设置")).toBeTruthy();

    // 昼夜皮肤名与色样来自同一份 UiConfig / 共享色板
    const day = screen.getByTestId("skin-sample-day");
    const night = screen.getByTestId("skin-sample-night");
    expect(day.getAttribute("data-skin-key")).toBe("lmist");
    expect(day.getAttribute("data-pg")).toBe(SKIN_SWATCHES.lmist.pg);
    expect(day.textContent).toContain("雾青");
    expect(night.getAttribute("data-skin-key")).toBe("ndeep");
    expect(night.getAttribute("data-pg")).toBe(SKIN_SWATCHES.ndeep.pg);
    expect(night.textContent).toContain("深青");

    // 摘要：字体/圆角/品牌点缀 + 来源行
    const summary = screen.getByTestId("host-appearance-summary").textContent ?? "";
    expect(summary).toContain("圆润");
    expect(summary).toContain("18px");
    expect(summary).toContain("顶部细线");
    expect(screen.getByTestId("host-appearance-source").textContent).toContain("使用主机下发");
    // 手机上不存在「保存并下发」入口（网页编辑只写本页用户层，不写宿主）
    expect(screen.queryByText("保存并下发")).toBeNull();
  });

  it("点日夜/字号/声音即时重渲染，且只写本地偏好（主机配置写调用 0）", () => {
    applyUiConfig(CONFIG);
    const fetchSpy = vi.fn(async () => {
      throw new Error("设置页不得发起任何网络请求");
    });
    vi.stubGlobal("fetch", fetchSpy);
    const invokeSpy = vi.mocked(tauriInvokeMock);
    const invokeCallsBefore = invokeSpy.mock.calls.length;

    render(<RemoteSettings onBack={vi.fn()} />);

    // 默认 dark（matchMedia=false）→ 点白天
    expect(screen.getByTestId("theme-option-dark").getAttribute("aria-pressed")).toBe("true");
    fireEvent.click(screen.getByTestId("theme-option-light"));
    expect(screen.getByTestId("theme-option-light").getAttribute("aria-pressed")).toBe("true");
    expect(document.documentElement.classList.contains("dark")).toBe(false);

    // 字号 125%
    fireEvent.click(screen.getByTestId("text-size-option-large"));
    expect(screen.getByTestId("text-size-option-large").getAttribute("aria-pressed")).toBe("true");

    // 声音：开 → 关
    expect(screen.getByTestId("sound-pref-toggle").getAttribute("aria-pressed")).toBe("true");
    fireEvent.click(screen.getByTestId("sound-pref-toggle"));
    expect(screen.getByTestId("sound-pref-toggle").getAttribute("aria-pressed")).toBe("false");
    expect(screen.getByTestId("sound-pref-toggle").textContent).toContain("关闭");

    // 三项均已落到本地记录
    expect(currentRemotePreferences()).toEqual({
      version: 1,
      theme: "light",
      textSize: "large",
      uiScale: 100,
      fontScale: 1.25,
      sound: false,
      attachmentEntry: true,
    });

    // 主机写调用 / 网络请求均为 0：手机不改 desktop remote_ui_config
    expect(fetchSpy).not.toHaveBeenCalled();
    const hostWrites = invokeSpy.mock.calls
      .slice(invokeCallsBefore)
      .filter(([command]) => command === "set_setting");
    expect(hostWrites).toHaveLength(0);
  });

  it("本地三项偏好在重开设置（模块快照重建）后恢复", () => {
    applyUiConfig(CONFIG);
    const first = render(<RemoteSettings onBack={vi.fn()} />);
    fireEvent.click(screen.getByTestId("theme-option-light"));
    fireEvent.click(screen.getByTestId("text-size-option-compact"));
    fireEvent.click(screen.getByTestId("sound-pref-toggle"));
    expect(currentRemotePreferences()).toMatchObject({
      theme: "light",
      fontScale: 0.75,
      sound: false,
      attachmentEntry: true,
    });
    first.unmount();

    // 模拟刷新：清空模块快照后仅凭 localStorage 记录重建
    setRemotePreferencesScope("https://scope-a.example");
    render(<RemoteSettings onBack={vi.fn()} />);
    expect(screen.getByTestId("theme-option-light").getAttribute("aria-pressed")).toBe("true");
    expect(screen.getByTestId("text-size-option-compact").getAttribute("aria-pressed")).toBe(
      "true"
    );
    expect(screen.getByTestId("sound-pref-toggle").getAttribute("aria-pressed")).toBe("false");
  });

  it("断连来源如实：镜像 → 使用最近收到的设置；无配置 → 使用默认皮肤，不冒充已同步", () => {
    // 镜像：localStorage 有最近收到的一份 UiConfig，但没有本次会话的主机下发
    localStorage.setItem(
      "mam-ui-config",
      JSON.stringify({
        daySkin: "lpure",
        nightSkin: "npure",
        font: "std",
        radius: 12,
        accent: "edge",
      })
    );
    applyInitialUiConfig();
    const { unmount } = render(<RemoteSettings onBack={vi.fn()} />);
    expect(screen.getByTestId("host-appearance-source").textContent).toContain(
      "使用最近收到的设置"
    );
    expect(screen.getByTestId("host-appearance-source").textContent).not.toContain("使用主机下发");
    expect(screen.getByTestId("skin-sample-day").textContent).toContain("极简纯白");
    unmount();

    // 无配置（全新页面）：回退默认皮肤，来源必须写「使用默认皮肤」
    localStorage.removeItem("mam-ui-config");
    resetUiConfigForTests();
    applyUiConfig(null);
    render(<RemoteSettings onBack={vi.fn()} />);
    expect(screen.getByTestId("host-appearance-source").textContent).toContain("使用默认皮肤");
    expect(screen.getByTestId("host-appearance-source").textContent).not.toContain("使用主机下发");
    expect(screen.getByTestId("host-appearance-source").textContent).not.toContain(
      "使用最近收到的设置"
    );
    expect(screen.getByTestId("skin-sample-day").textContent).toContain("暖白纸感");
    expect(screen.getByTestId("skin-sample-night").textContent).toContain("暖黑纸感");
  });

  it("镜像已应用后 /ui-config 返回 null（403）：保留镜像皮肤并如实标为最近收到的设置", () => {
    localStorage.setItem(
      "mam-ui-config",
      JSON.stringify({
        daySkin: "lmist",
        nightSkin: "ndeep",
        font: "round",
        radius: 18,
        accent: "top",
      })
    );
    applyInitialUiConfig();
    expect(currentUiConfigSource()).toBe("mirror");

    // main.tsx：fetchUiConfig 403 → applyUiConfig(null)。不得清空显示，也不得冒充「使用主机下发」
    applyUiConfig(null);
    expect(currentUiConfigSource()).toBe("mirror");

    render(<RemoteSettings onBack={vi.fn()} />);
    expect(screen.getByTestId("host-appearance-source").textContent).toContain(
      "使用最近收到的设置"
    );
    expect(screen.getByTestId("skin-sample-day").getAttribute("data-skin-key")).toBe("lmist");
    expect(screen.getByTestId("skin-sample-night").getAttribute("data-skin-key")).toBe("ndeep");
    expect(screen.getByTestId("host-appearance-summary").textContent).toContain("18px");
  });

  it("设置页打开后收到主机 UiConfig：摘要/来源即时更新，无需重开", () => {
    render(<RemoteSettings onBack={vi.fn()} />);
    expect(screen.getByTestId("host-appearance-source").textContent).toContain("使用默认皮肤");
    expect(screen.getByTestId("skin-sample-day").getAttribute("data-skin-key")).toBe("lpaper");

    act(() => {
      applyUiConfig({
        daySkin: "lpure",
        nightSkin: "npure",
        font: "serif",
        radius: 22,
        accent: "tint",
      });
    });

    expect(screen.getByTestId("host-appearance-source").textContent).toContain("使用主机下发");
    expect(screen.getByTestId("skin-sample-day").getAttribute("data-skin-key")).toBe("lpure");
    expect(screen.getByTestId("skin-sample-night").getAttribute("data-skin-key")).toBe("npure");
    expect(screen.getByTestId("host-appearance-summary").textContent).toContain("22px");
  });
});

// ============================================================
// App 集成：设置层往返保留工作区 + 字号共享 + 跨档/全屏
// ============================================================

function sessionFixture(): Session {
  return {
    id: "sess-a",
    agentType: "claude",
    projectName: "proj-a",
    projectPath: "/tmp/proj-a",
    title: "设置往返任务",
    gitBranch: null,
    githubUrl: null,
    status: "processing",
    lastMessage: null,
    lastMessageRole: null,
    lastActivityAt: "2026-09-15T00:00:00Z",
    pid: 1,
    cpuUsage: 0,
    activeSubagentCount: 0,
    form: "cli",
    jumpSupported: false,
    unread: false,
  };
}

function sessionsPayload(): SessionsResponse {
  return {
    hostId: "board-test-host",
    sessions: [sessionFixture()],
    totalCount: 1,
    waitingCount: 0,
  };
}

function installSse(snapshot: SessionsResponse) {
  class ScriptedEventSource extends MockEventSource {
    constructor(url: string) {
      super(url);
      setTimeout(() => this.emit("snapshot", snapshot), 0);
    }
  }
  vi.stubGlobal("EventSource", ScriptedEventSource);
}

interface AppFetchCounters {
  messageReads: number;
}

function installAppFetch(counters: AppFetchCounters) {
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL) => {
      const url = new URL(String(input), "http://localhost");
      if (url.pathname.endsWith("/m/api/v1/host")) {
        return new Response(
          JSON.stringify({
            host: {
              hostId: "board-test-host",
              name: "JARVIS-Mac",
              platform: "macos",
              version: "0.4.1",
            },
            enabledTools: ["claude"],
            installedTools: ["claude"],
          }),
          { status: 200 }
        );
      }
      if (url.pathname.endsWith("/m/api/v1/sessions")) {
        return new Response(JSON.stringify(sessionsPayload()), { status: 200 });
      }
      if (url.pathname.endsWith("/session-messages/guarded")) {
        counters.messageReads += 1;
        return new Response(
          JSON.stringify({
            hostId: "board-test-host",
            messages: [
              {
                seq: 0,
                role: "user",
                kind: "user",
                content: "A 消息",
                ts: 1,
                collapsed: false,
              },
            ],
            truncated: false,
          }),
          { status: 200 }
        );
      }
      if (url.pathname.endsWith("/session-files/guarded")) {
        return new Response(
          JSON.stringify({
            hostId: "board-test-host",
            files: [
              { path: "/tmp/proj-a/readme.md", lastSeq: 1, lastTs: 1000, hits: 1, modified: true },
            ],
            truncated: false,
          }),
          { status: 200 }
        );
      }
      if (url.pathname.endsWith("/file")) {
        return new Response(JSON.stringify({ content: "文件内容", mime: "text/plain" }), {
          status: 200,
        });
      }
      if (url.pathname.endsWith("/session-subagents")) {
        return new Response(JSON.stringify({ subagents: [] }), { status: 200 });
      }
      if (url.pathname.endsWith("/session-send-info")) {
        return new Response(
          JSON.stringify({ injectable: true, channels: ["tmux"], visibility: "realtime" }),
          { status: 200 }
        );
      }
      if (url.pathname.endsWith("/session-question")) {
        return new Response(JSON.stringify({ available: false, questions: [] }), { status: 200 });
      }
      if (url.pathname.endsWith("/session-approve-options")) {
        return new Response(
          JSON.stringify({
            available: false,
            options: [],
            verifiedWith: "test",
            currentVersion: null,
            drift: false,
          }),
          { status: 200 }
        );
      }
      throw new Error(`unexpected fetch: ${url}`);
    })
  );
}

function openSession() {
  const card = screen.getByText("proj-a").closest("li");
  expect(card).not.toBeNull();
  fireEvent.click(card as HTMLLIElement);
}

/** 设置入口：有对话顶栏时直接点 settings-open；仅看板时走看板齿轮菜单。
 *  顶栏不再有 ⋯ 二级入口（字号统一归设置）。 */
async function openSettings() {
  if (screen.queryByTestId("settings-open") !== null) {
    fireEvent.click(screen.getByTestId("settings-open"));
  } else {
    fireEvent.click(screen.getByTestId("board-settings-menu"));
  }
  expect(await screen.findByTestId("remote-settings-page")).toBeTruthy();
}

describe("C11 主机事件连续发生时的焦点", () => {
  beforeEach(() => {
    resetPairingEpochForTests();
    resetConfirmedHostIdForTests();
  });

  it("换机关闭设置回焦齿轮后，当前代际 403 将焦点移到配对标题", async () => {
    let hostId = "host-a";
    let forbidden = false;
    const snapshot = () => ({
      ...sessionsPayload(),
      hostId,
      sessions: [{ ...sessionFixture(), form: "app" as const }],
    });
    class HostEvents extends MockEventSource {
      constructor(url: string) {
        super(url);
        setTimeout(() => this.emit("snapshot", snapshot()), 0);
      }
    }
    vi.stubGlobal("EventSource", HostEvents);
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const path = new URL(String(input), "http://localhost").pathname;
        if (path.endsWith("/m/api/v1/host")) {
          return new Response(
            JSON.stringify({
              host: { hostId, name: hostId, platform: "macos", version: "0.4.1" },
              enabledTools: ["claude"],
              installedTools: ["claude"],
            })
          );
        }
        if (path.endsWith("/m/api/v1/sessions")) {
          return forbidden
            ? new Response("{}", { status: 403 })
            : new Response(JSON.stringify(snapshot()));
        }
        if (path.endsWith("/session-hide/guarded"))
          return new Response(JSON.stringify({ ok: true }));
        return new Response("{}", { status: 404 });
      })
    );
    vi.spyOn(window, "confirm").mockReturnValue(true);
    render(<App />);
    await screen.findByText("proj-a");
    await screen.findByText("host-a");
    await openSettings();
    await waitFor(() =>
      expect(document.activeElement).toBe(screen.getByTestId("remote-settings-back"))
    );

    hostId = "host-b";
    await act(async () => MockEventSource.latest().emit("snapshot", snapshot()));
    await screen.findByText("host-b");
    await waitFor(() => expect(screen.queryByTestId("remote-settings-page")).toBeNull());
    await waitFor(() =>
      expect(document.activeElement).toBe(screen.getByTestId("board-settings-menu"))
    );

    forbidden = true;
    fireEvent.click(screen.getByTestId("card-close-sess-a"));
    expect(await screen.findByTestId("pin-input")).toBeTruthy();
    expect(document.activeElement).toBe(screen.getByRole("heading", { level: 1 }));
  });

  it("首次配对探测返回 403 时不抢占已有焦点", async () => {
    vi.useFakeTimers();
    vi.stubGlobal("EventSource", MockEventSource);
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const path = new URL(String(input), "http://localhost").pathname;
        return new Response("{}", { status: path.endsWith("/m/api/v1/sessions") ? 403 : 404 });
      })
    );
    try {
      render(
        <>
          <button type="button">已有焦点</button>
          <App />
        </>
      );
      const existingFocus = screen.getByRole("button", { name: "已有焦点" });
      existingFocus.focus();
      expect(document.activeElement).toBe(existingFocus);
      await act(async () => {
        await vi.advanceTimersByTimeAsync(30_000);
      });
      expect(screen.getByTestId("pin-input")).toBeTruthy();
      expect(document.activeElement).toBe(existingFocus);
    } finally {
      vi.useRealTimers();
    }
  });
});

describe("T07 App 集成：设置页面层", () => {
  it("关闭设置后恢复同一会话、草稿、滚动、文件筛选与预览目标；Board 常驻未卸载", async () => {
    const counters: AppFetchCounters = { messageReads: 0 };
    installSse(sessionsPayload());
    installAppFetch(counters);
    render(<App />);

    expect(await screen.findByText("proj-a")).toBeTruthy();
    openSession();
    expect(await screen.findByText("A 消息")).toBeTruthy();
    // 双栏档默认乙丙：文件面板打开后丙应可见
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("bc");
    const detailHeader = screen.getByTestId("detail-back");
    const messageReadsBeforeSettings = counters.messageReads;

    // 横屏 jsdom（1024×768）进入详情即默认打开文件看板：直接改档位并打开预览
    expect(await screen.findByTestId("file-scope-select")).toBeTruthy();
    fireEvent.change(screen.getByTestId("file-scope-select"), { target: { value: "500" } });
    await waitFor(() =>
      expect((screen.getByTestId("file-scope-select") as HTMLSelectElement).value).toBe("500")
    );
    fireEvent.click(await screen.findByTestId("file-row-0-open"));
    expect(await screen.findByTestId("file-preview")).toBeTruthy();

    // 草稿 + 阅读位置
    const input = screen.getByTestId("composer-input") as HTMLTextAreaElement;
    await waitFor(() => expect(input.disabled).toBe(false));
    fireEvent.change(input, { target: { value: "设置往返草稿" } });
    const area = screen.getByTestId("message-area");
    Object.defineProperty(area, "scrollHeight", { value: 5000, configurable: true });
    Object.defineProperty(area, "clientHeight", { value: 1000, configurable: true });
    area.scrollTop = 1500;
    fireEvent.scroll(area);

    // 打开设置：Board / 详情都仍在 DOM（页面层是覆盖，不是替换）
    await openSettings();
    expect(screen.getByTestId("board-root")).toBeTruthy();
    expect(screen.getByTestId("detail-back")).toBe(detailHeader);
    expect(screen.getByTestId("file-preview")).toBeTruthy();

    // 设置里改本地主题/声音：同步反映到看板顶栏（返回后可见）
    fireEvent.click(screen.getByTestId("theme-option-light"));
    fireEvent.click(screen.getByTestId("sound-pref-toggle"));
    expect(screen.getByTestId("theme-toggle").getAttribute("aria-label")).toBe("切换到深色模式");
    expect(screen.getByTestId("sound-toggle").getAttribute("aria-pressed")).toBe("false");

    // 返回工作区：同一会话 DOM、草稿、滚动、筛选、预览目标原样
    fireEvent.click(screen.getByTestId("remote-settings-back"));
    await waitFor(() => expect(screen.queryByTestId("remote-settings-page")).toBeNull());
    expect(screen.getByTestId("detail-back")).toBe(detailHeader);
    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toBe(
      "设置往返草稿"
    );
    expect(screen.getByTestId("message-area").scrollTop).toBe(1500);
    expect(screen.getByTestId("file-preview")).toBeTruthy();
    expect(screen.getByTestId("preview-shell").getAttribute("data-open")).toBe("file");
    fireEvent.click(screen.getByTestId("preview-back-list"));
    expect(await screen.findByTestId("file-scope-select")).toHaveValue("500");

    // 设置期间不重拉消息
    expect(counters.messageReads).toBe(messageReadsBeforeSettings);
  });

  it("看板顶栏主题/提示音与设置页双向同值（本地偏好单一来源）", async () => {
    const counters: AppFetchCounters = { messageReads: 0 };
    installSse(sessionsPayload());
    installAppFetch(counters);
    render(<App />);

    expect(await screen.findByText("proj-a")).toBeTruthy();
    // 默认深色 + 提示音开：点看板顶栏翻转为浅色/关
    expect(screen.getByTestId("theme-toggle").getAttribute("aria-label")).toBe("切换到浅色模式");
    fireEvent.click(screen.getByTestId("theme-toggle"));
    fireEvent.click(screen.getByTestId("sound-toggle"));
    expect(screen.getByTestId("theme-toggle").getAttribute("aria-label")).toBe("切换到深色模式");
    expect(screen.getByTestId("sound-toggle").getAttribute("aria-pressed")).toBe("false");

    // 设置页读到同一值
    await openSettings();
    expect(screen.getByTestId("theme-option-light").getAttribute("aria-pressed")).toBe("true");
    expect(screen.getByTestId("sound-pref-toggle").getAttribute("aria-pressed")).toBe("false");

    // 设置页改回深色/开 → 返回看板顶栏同步
    fireEvent.click(screen.getByTestId("theme-option-dark"));
    fireEvent.click(screen.getByTestId("sound-pref-toggle"));
    fireEvent.click(screen.getByTestId("remote-settings-back"));
    await waitFor(() => expect(screen.queryByTestId("remote-settings-page")).toBeNull());
    expect(screen.getByTestId("theme-toggle").getAttribute("aria-label")).toBe("切换到浅色模式");
    expect(screen.getByTestId("sound-toggle").getAttribute("aria-pressed")).toBe("true");
  });

  it("设置页打开时焦点进入返回按钮、背景 inert；关闭后焦点回到触发按钮", async () => {
    const counters: AppFetchCounters = { messageReads: 0 };
    installSse(sessionsPayload());
    installAppFetch(counters);
    render(<App />);

    expect(await screen.findByText("proj-a")).toBeTruthy();
    // C11：仅看板无 App 顶栏，设置入口在看板齿轮菜单里
    expect(screen.queryByTestId("workspace-bar")).toBeNull();
    const gear = screen.getByTestId("board-settings-menu") as HTMLButtonElement;
    gear.focus();
    fireEvent.click(gear);

    const page = await screen.findByTestId("remote-settings-page");
    await waitFor(() =>
      expect(document.activeElement).toBe(screen.getByTestId("remote-settings-back"))
    );
    // 背景工作区仍挂载，但整体 inert；设置页是它的兄弟层而非子节点
    expect(screen.getByTestId("workspace-shell").hasAttribute("inert")).toBe(true);
    expect(page.closest('[data-testid="workspace-shell"]')).toBeNull();

    fireEvent.click(screen.getByTestId("remote-settings-back"));
    await waitFor(() => expect(screen.queryByTestId("remote-settings-page")).toBeNull());
    expect(screen.getByTestId("workspace-shell").hasAttribute("inert")).toBe(false);
    // UI-3：齿轮是常驻直达键（无二级菜单可卸载）；焦点归位由下方回归用例验证。
    expect(screen.getByTestId("board-settings-menu")).toBeTruthy();
  });

  it("看板齿轮进设置后返回，焦点应回到仍挂载的齿轮按钮", async () => {
    const counters: AppFetchCounters = { messageReads: 0 };
    installSse(sessionsPayload());
    installAppFetch(counters);
    render(<App />);
    expect(await screen.findByText("proj-a")).toBeTruthy();
    await openSettings();
    fireEvent.click(screen.getByTestId("remote-settings-back"));
    await waitFor(() => expect(screen.queryByTestId("remote-settings-page")).toBeNull());
    expect(document.activeElement).toBe(screen.getByTestId("board-settings-menu"));
  });

  it("看板入口在缩窗后隐藏时，关闭设置将焦点转到可见会话菜单", async () => {
    class ControlledResizeObserver {
      static instances: ControlledResizeObserver[] = [];
      constructor(private readonly callback: ResizeObserverCallback) {
        ControlledResizeObserver.instances.push(this);
      }
      observe() {}
      unobserve() {}
      disconnect() {}
      trigger(width: number) {
        this.callback(
          [{ contentRect: { width } } as ResizeObserverEntry],
          this as unknown as ResizeObserver
        );
      }
    }
    const resize = (width: number) => {
      act(() => {
        for (const observer of ControlledResizeObserver.instances) observer.trigger(width);
      });
    };
    vi.stubGlobal("ResizeObserver", ControlledResizeObserver);
    installSse(sessionsPayload());
    installAppFetch({ messageReads: 0 });
    render(<App />);

    expect(await screen.findByText("proj-a")).toBeTruthy();
    openSession();
    expect(await screen.findByText("A 消息")).toBeTruthy();
    resize(1300);
    expect(screen.getByTestId("workspace-grid")).toHaveAttribute("data-layout", "abc");
    const gear = screen.getByTestId("board-settings-menu") as HTMLButtonElement;
    const nativeFocus = gear.focus.bind(gear);
    // jsdom 不阻止 hidden 祖先内的元素获取焦点，模拟浏览器的实际行为。
    vi.spyOn(gear, "focus").mockImplementation(() => {
      if (!gear.closest("[hidden]")) nativeFocus();
    });
    fireEvent.click(gear);
    fireEvent.click(screen.getByTestId("board-settings-menu"));
    expect(await screen.findByTestId("remote-settings-page")).toBeTruthy();
    resize(1000);
    expect(screen.getByTestId("workspace-grid")).toHaveAttribute("data-layout", "bc");
    expect(screen.getByTestId("workspace-pane-a")).toHaveAttribute("hidden");
    expect(gear.isConnected).toBe(true);
    fireEvent.click(screen.getByTestId("remote-settings-back"));
    await waitFor(() => expect(screen.queryByTestId("remote-settings-page")).toBeNull());
    // UI-3：设置入口已是顶栏直达键（不再藏在 ⋯ 菜单里），焦点回落到
    // 「刚才触发设置的那个可见按钮」——看板齿轮此时已 hidden，故回落到顶栏设置键。
    expect(document.activeElement).toBe(screen.getByTestId("settings-open"));
  });

  it("会话菜单进入设置后返回，焦点回到会话菜单按钮", async () => {
    installSse(sessionsPayload());
    installAppFetch({ messageReads: 0 });
    render(<App />);

    expect(await screen.findByText("proj-a")).toBeTruthy();
    openSession();
    expect(await screen.findByText("A 消息")).toBeTruthy();
    // UI-3：settings-open 是顶栏直达键，点击它直接进设置（无需先开 ⋯ 菜单），
    // 关闭后焦点回落到**同一个入口按钮**（从哪进回哪）。
    const settingsBtn = screen.getByTestId("settings-open");
    fireEvent.click(settingsBtn);
    expect(await screen.findByTestId("remote-settings-page")).toBeTruthy();
    fireEvent.click(screen.getByTestId("remote-settings-back"));
    await waitFor(() => expect(screen.queryByTestId("remote-settings-page")).toBeNull());
    expect(document.activeElement).toBe(settingsBtn);
  });

  it("设置选中字号与详情快捷字号共用同一偏好（双向即时）", async () => {
    const counters: AppFetchCounters = { messageReads: 0 };
    installSse(sessionsPayload());
    installAppFetch(counters);
    render(<App />);

    expect(await screen.findByText("proj-a")).toBeTruthy();
    openSession();
    expect(await screen.findByText("A 消息")).toBeTruthy();
    expect(screen.getByTestId("message-area").getAttribute("data-font-scale")).toBe("1");

    await openSettings();
    fireEvent.click(screen.getByTestId("text-size-option-large"));
    fireEvent.click(screen.getByTestId("remote-settings-back"));
    await waitFor(() => expect(screen.queryByTestId("remote-settings-page")).toBeNull());

    expect(screen.getByTestId("message-area").getAttribute("data-font-scale")).toBe("1.25");
    // 顶栏不再有重复字号入口；设置页回显同一值
    expect(screen.queryByTestId("conversation-more")).toBeNull();
    expect(screen.queryByTestId("font-scale-select")).toBeNull();
    await openSettings();
    expect(screen.getByTestId("text-size-option-large").getAttribute("aria-pressed")).toBe("true");
    // 设置页改「小」→ 正文即时 0.5，再次打开仍回显同一值
    fireEvent.click(screen.getByTestId("text-size-option-small"));
    expect(screen.getByTestId("message-area").getAttribute("data-font-scale")).toBe("0.5");
    fireEvent.click(screen.getByTestId("remote-settings-back"));
    await openSettings();
    expect(screen.getByTestId("text-size-option-small").getAttribute("aria-pressed")).toBe("true");
    fireEvent.click(screen.getByTestId("remote-settings-back"));
  });

  it("设置打开期间跨档：关闭后按当前档应用布局；仅详情跨档仍保持丙", async () => {
    class ControlledResizeObserver {
      static instances: ControlledResizeObserver[] = [];
      private readonly callback: ResizeObserverCallback;
      readonly targets: Element[] = [];
      constructor(callback: ResizeObserverCallback) {
        this.callback = callback;
        ControlledResizeObserver.instances.push(this);
      }
      observe(target: Element) {
        this.targets.push(target);
      }
      unobserve() {}
      disconnect() {}
      trigger(width: number) {
        this.callback(
          [{ contentRect: { width } } as ResizeObserverEntry],
          this as unknown as ResizeObserver
        );
      }
    }
    const triggerWidth = (width: number) => {
      act(() => {
        for (const observer of ControlledResizeObserver.instances) observer.trigger(width);
      });
    };
    vi.stubGlobal("ResizeObserver", ControlledResizeObserver);
    const counters: AppFetchCounters = { messageReads: 0 };
    installSse(sessionsPayload());
    installAppFetch(counters);
    render(<App />);

    expect(await screen.findByText("proj-a")).toBeTruthy();
    openSession();
    expect(await screen.findByText("A 消息")).toBeTruthy();
    triggerWidth(1300);
    expect(screen.getByTestId("workspace-grid").getAttribute("data-tier")).toBe("3");
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("abc");

    // 仅详情（丙）：打开设置，跨档后仍保持丙（独立阅读由丙承接，无全屏层）
    fireEvent.click(screen.getByTestId("layout-control"));
    fireEvent.click(screen.getByTestId("layout-option-c"));
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("c");
    await openSettings();
    triggerWidth(1000);
    fireEvent.click(screen.getByTestId("remote-settings-back"));
    await waitFor(() => expect(screen.queryByTestId("remote-settings-page")).toBeNull());
    expect(screen.getByTestId("workspace-grid").getAttribute("data-tier")).toBe("2");
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("c");

    // 从仅详情返回：已跨档 → 采用当前双栏档默认（乙丙），不回三栏时代的甲乙丙
    fireEvent.click(screen.getByTestId("detail-back"));
    expect(screen.getByTestId("workspace-grid").getAttribute("data-layout")).toBe("bc");
  });
});

// ============================================================
// C11：附件入口偏好（attachment-pref-toggle）
// ============================================================

describe("C11 附件入口偏好开关", () => {
  it("attachment-pref-toggle 默认开启（aria-pressed=true），attachmentEntry 默认 true", () => {
    expect(currentRemotePreferences().attachmentEntry).toBe(true);
    render(<RemoteSettings onBack={vi.fn()} />);
    expect(screen.getByTestId("attachment-pref-toggle").getAttribute("aria-pressed")).toBe("true");
  });

  it("点击关闭 → aria-pressed=false 并落到当前 host scope 的记录；再点回 true", () => {
    render(<RemoteSettings onBack={vi.fn()} />);
    const toggle = () => screen.getByTestId("attachment-pref-toggle");
    const stored = () =>
      JSON.parse(localStorage.getItem(remotePreferencesKey("https://scope-a.example")) ?? "null");

    fireEvent.click(toggle());
    expect(toggle().getAttribute("aria-pressed")).toBe("false");
    expect(stored()).toMatchObject({ version: 1, attachmentEntry: false });
    expect(currentRemotePreferences().attachmentEntry).toBe(false);

    fireEvent.click(toggle());
    expect(toggle().getAttribute("aria-pressed")).toBe("true");
    expect(stored()).toMatchObject({ attachmentEntry: true });
  });

  it("开关按配对主机隔离：A 关闭不影响 B；切回 A 仍为关闭", () => {
    updateRemotePreferences({ attachmentEntry: false });
    setRemotePreferencesScope("https://host-b.example");
    expect(currentRemotePreferences().attachmentEntry).toBe(true);
    setRemotePreferencesScope("https://scope-a.example");
    expect(currentRemotePreferences().attachmentEntry).toBe(false);
  });

  it("v1 旧记录缺 attachmentEntry 字段时按 true 解析", () => {
    localStorage.setItem(
      remotePreferencesKey(),
      JSON.stringify({ version: 1, theme: "light", fontScale: 1.25, sound: false })
    );
    expect(currentRemotePreferences()).toEqual({
      version: 1,
      theme: "light",
      textSize: "large",
      uiScale: 100,
      fontScale: 1.25,
      sound: false,
      attachmentEntry: true,
    });
  });

  it("附件说明文案（mobile.composer.attachHint）在设置页常显，无需展开", () => {
    render(<RemoteSettings onBack={vi.fn()} />);
    expect(screen.getByText(/附件将保存到用户项目目录/)).toBeTruthy();
    // 关闭开关后说明仍在（说明与开关状态无关）
    fireEvent.click(screen.getByTestId("attachment-pref-toggle"));
    expect(screen.getByText(/附件将保存到用户项目目录/)).toBeTruthy();
  });
});
