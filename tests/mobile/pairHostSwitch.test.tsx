// F05：同一 origin 换绑不同主机（A → B）不得恢复旧操作上下文。
//
// 场景：同一地址先配对主机 A，打开会话、输入草稿、打开预览、改非默认偏好；
// 随后设备失效（403）回到配对页，再以同一 PIN 配对主机 B（B 的 host 载荷
// name/platform 与 A 不同，但工具与会话 ID 相同）。断言 B 停在看板：
// - 不显示 A 的会话详情，不凭旧 selected 发 /session-messages、/session-files；
// - 不恢复 A 的草稿/预览（重新打开同 ID 会话为空）；
// - 不套用 A 的偏好（默认主题、B 槽位无记录）；
// - 主机身份未到达时同样保守，且不允许打开 B 的会话。
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import App from "@/mobile/App";
import {
  REMOTE_PREFERENCES_PENDING_SCOPE,
  remotePreferencesHostMapKey,
  remotePreferencesKey,
  setRemotePreferencesScope,
} from "@/mobile/remote-preferences";
import type { Session, SessionsResponse } from "@/types/session";
import { MockEventSource } from "./eventSourceMock";
import { pinZhNavigator } from "./pinZhNavigator";

let unpinZh: () => void;

beforeAll(async () => {
  unpinZh = await pinZhNavigator();
});

afterAll(() => {
  unpinZh();
});

const SESSION_ID = "sess-shared";
const HOST_A = "host-a|macos";
const HOST_B = "host-b|macos";

function sessionFixture(overrides: Partial<Session> = {}): Session {
  return {
    id: SESSION_ID,
    agentType: "claude",
    projectName: "proj-shared",
    projectPath: "/tmp/proj-shared",
    title: "共享会话",
    gitBranch: null,
    githubUrl: null,
    status: "processing",
    lastMessage: null,
    lastMessageRole: null,
    lastActivityAt: "2026-11-26T00:00:00Z",
    pid: 1,
    cpuUsage: 0,
    activeSubagentCount: 0,
    form: "app",
    jumpSupported: false,
    unread: false,
    ...overrides,
  };
}

function okSessions(sessions: Session[]): SessionsResponse {
  return { sessions, totalCount: sessions.length, waitingCount: 0 };
}

/** 脚本化 EventSource：每次新建连接（含重新配对后的重挂载）都送达当前快照 */
function installSse(getSnapshot: () => SessionsResponse) {
  class ScriptedEventSource extends MockEventSource {
    constructor(url: string) {
      super(url);
      setTimeout(() => this.emit("snapshot", getSnapshot()), 0);
    }
  }
  vi.stubGlobal("EventSource", ScriptedEventSource);
}

function hostResponse(name: string): Response {
  return new Response(
    JSON.stringify({
      host: { name, platform: "macos", version: "0.4.1" },
      enabledTools: ["claude"],
      installedTools: ["claude"],
    }),
    { status: 200 }
  );
}

interface FetchCounters {
  messageReads: number;
  fileReads: number;
}

interface FetchHarnessOptions {
  /** 会话列表响应：ok=200 当前快照；forbidden=403 设备失效 */
  getSessionsStatus: () => "ok" | "forbidden";
  /** host 载荷：正常返回或保持挂起（模拟主机身份晚到/不到） */
  getHost: () => Response | Promise<Response>;
}

function installFetch(options: FetchHarnessOptions, counters: FetchCounters) {
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL) => {
      const url = new URL(String(input), "http://localhost");
      if (url.pathname.endsWith("/m/api/v1/host")) return options.getHost();
      if (url.pathname.endsWith("/m/api/v1/sessions")) {
        return options.getSessionsStatus() === "forbidden"
          ? new Response(JSON.stringify({ error: "unpaired" }), { status: 403 })
          : new Response(JSON.stringify(okSessions([sessionFixture()])), { status: 200 });
      }
      if (url.pathname.endsWith("/session-messages")) {
        counters.messageReads += 1;
        return new Response(
          JSON.stringify({
            messages: [
              {
                seq: 0,
                role: "user",
                kind: "user",
                content: "共享会话首条",
                ts: 1,
                collapsed: false,
              },
            ],
            truncated: false,
          }),
          { status: 200 }
        );
      }
      if (url.pathname.endsWith("/session-files")) {
        counters.fileReads += 1;
        return new Response(
          JSON.stringify({
            files: [
              {
                path: "/tmp/proj-shared/readme.md",
                lastSeq: 1,
                lastTs: 1000,
                hits: 1,
                modified: true,
              },
            ],
            truncated: false,
          }),
          { status: 200 }
        );
      }
      if (url.pathname.endsWith("/file")) {
        return new Response(JSON.stringify({ content: "A 文件内容", mime: "text/plain" }), {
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
      if (url.pathname.endsWith("/session-close") || url.pathname.endsWith("/session-hide")) {
        return new Response(JSON.stringify({ ok: true }), { status: 200 });
      }
      if (url.pathname.endsWith("/m/api/v1/pair/pin")) {
        return new Response(JSON.stringify({ ok: true }), { status: 200 });
      }
      return new Response(JSON.stringify({ error: "not_found" }), { status: 404 });
    })
  );
}

function installMatchMedia() {
  Object.defineProperty(window, "matchMedia", {
    configurable: true,
    writable: true,
    value: (query: string) => ({
      matches: false,
      media: query,
      onchange: null,
      addListener: () => {},
      removeListener: () => {},
      addEventListener: () => {},
      removeEventListener: () => {},
      dispatchEvent: () => false,
    }),
  });
}

beforeEach(() => {
  localStorage.clear();
  setRemotePreferencesScope(REMOTE_PREFERENCES_PENDING_SCOPE);
  document.documentElement.classList.remove("dark");
  installMatchMedia();
  MockEventSource.reset();
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

function card(): HTMLLIElement {
  const li = screen.getByText("proj-shared").closest("li");
  expect(li).not.toBeNull();
  return li as HTMLLIElement;
}

async function openCardAndWaitForDetail() {
  fireEvent.click(card());
  expect(await screen.findByTestId("session-detail")).toBeTruthy();
}

/** 设备失效：点卡片归档 → hideSession 后刷新会话列表，返回 403 → 回配对页 */
async function invalidatePairing(sessionsStatus: { value: "ok" | "forbidden" }) {
  sessionsStatus.value = "forbidden";
  fireEvent.click(screen.getByTestId(`card-close-${SESSION_ID}`));
  expect(await screen.findByTestId("pin-input")).toBeTruthy();
  expect(screen.queryByTestId("session-detail")).toBeNull();
}

async function repair(hostName: string) {
  // 宿主切换由 getHost 闭包控制；这里只提交 PIN 触发 onPaired → Board 重挂载
  const pin = screen.getByTestId("pin-input");
  fireEvent.change(pin, { target: { value: "1234" } });
  fireEvent.submit(pin.closest("form") as HTMLFormElement);
  expect(await screen.findByText("proj-shared")).toBeTruthy();
  expect(await screen.findByText(hostName)).toBeTruthy();
}

describe("F05：同一 origin 换绑不同主机不恢复旧上下文", () => {
  it("A→B：B 停在看板、不发详情请求、不恢复草稿/预览/偏好", async () => {
    const counters: FetchCounters = { messageReads: 0, fileReads: 0 };
    const sessionsStatus: { value: "ok" | "forbidden" } = { value: "ok" };
    let currentHost = "host-a";

    installSse(() => okSessions([sessionFixture()]));
    installFetch(
      {
        getSessionsStatus: () => sessionsStatus.value,
        getHost: () => hostResponse(currentHost),
      },
      counters
    );
    vi.spyOn(window, "confirm").mockReturnValue(true);
    render(<App />);

    await screen.findByText("proj-shared");
    await screen.findByText("host-a"); // A 的主机身份已上报

    // A：打开会话、输入草稿、打开文件预览
    await openCardAndWaitForDetail();
    expect(await screen.findByText("共享会话首条")).toBeTruthy();
    const input = screen.getByTestId("composer-input") as HTMLTextAreaElement;
    await waitFor(() => expect(input.disabled).toBe(false));
    fireEvent.change(input, { target: { value: "A 的草稿" } });
    fireEvent.click(await screen.findByTestId("file-row-0-open"));
    expect(await screen.findByTestId("file-preview")).toBeTruthy();

    // A：改非默认偏好（dark → light）
    expect(document.documentElement.classList.contains("dark")).toBe(true);
    fireEvent.click(screen.getByTestId("theme-toggle"));
    expect(document.documentElement.classList.contains("dark")).toBe(false);
    const origin = window.location.origin;
    const scopeA = `${origin}|${HOST_A}`;
    await waitFor(() => {
      expect(JSON.parse(localStorage.getItem(remotePreferencesKey(scopeA)) ?? "null")?.theme).toBe(
        "light"
      );
    });

    await invalidatePairing(sessionsStatus);
    const detailReadsAfterUnpair = counters.messageReads + counters.fileReads;

    // 同一地址重新配对主机 B（name/platform 与 A 不同，会话 ID 相同）
    currentHost = "host-b";
    await repair("host-b");

    // B 停在看板：无详情、无任何旧 selected 驱动的详情请求
    expect(screen.queryByTestId("session-detail")).toBeNull();
    expect(counters.messageReads + counters.fileReads).toBe(detailReadsAfterUnpair);

    // B 不套用 A 的偏好：默认深色、B 槽位为空，host-map 仍属 A
    expect(document.documentElement.classList.contains("dark")).toBe(true);
    expect(localStorage.getItem(remotePreferencesKey(`${origin}|${HOST_B}`))).toBeNull();
    expect(localStorage.getItem(remotePreferencesHostMapKey(origin))).toBe(HOST_A);

    // 用户主动打开 B 的同一个会话：草稿为空、预览未恢复到 A 的文件
    await openCardAndWaitForDetail();
    const bInput = screen.getByTestId("composer-input") as HTMLTextAreaElement;
    expect(bInput.value).toBe("");
    expect((await screen.findByTestId("preview-shell")).getAttribute("data-open")).toBe("none");
    expect(screen.queryByTestId("file-preview")).toBeNull();
  });

  it("B 的主机身份未到达：停在看板、禁止打开会话且不发详情请求", async () => {
    const counters: FetchCounters = { messageReads: 0, fileReads: 0 };
    const sessionsStatus: { value: "ok" | "forbidden" } = { value: "ok" };
    let currentHost: "host-a" | "deferred" = "host-a";
    let resolveHost: ((response: Response) => void) | null = null;
    const pendingHost = new Promise<Response>((resolve) => {
      resolveHost = resolve;
    });

    installSse(() => okSessions([sessionFixture()]));
    installFetch(
      {
        getSessionsStatus: () => sessionsStatus.value,
        getHost: () => (currentHost === "deferred" ? pendingHost : hostResponse("host-a")),
      },
      counters
    );
    vi.spyOn(window, "confirm").mockReturnValue(true);
    render(<App />);

    await screen.findByText("proj-shared");
    await screen.findByText("host-a");
    await openCardAndWaitForDetail();
    expect(await screen.findByText("共享会话首条")).toBeTruthy();

    await invalidatePairing(sessionsStatus);
    const detailReadsAfterUnpair = counters.messageReads + counters.fileReads;

    currentHost = "deferred";
    const pin = screen.getByTestId("pin-input");
    fireEvent.change(pin, { target: { value: "1234" } });
    fireEvent.submit(pin.closest("form") as HTMLFormElement);
    expect(await screen.findByText("proj-shared")).toBeTruthy();
    expect(screen.queryByText("host-b")).toBeNull(); // host 载荷尚未到达

    // 身份未确认：点卡片不得打开会话（保守回看板）
    fireEvent.click(card());
    await act(async () => {
      await Promise.resolve();
    });
    expect(screen.queryByTestId("session-detail")).toBeNull();
    expect(counters.messageReads + counters.fileReads).toBe(detailReadsAfterUnpair);

    // 身份到达后仍不自动恢复，但允许用户打开 B 的会话
    await act(async () => {
      resolveHost?.(hostResponse("host-b"));
      await Promise.resolve();
    });
    expect(await screen.findByText("host-b")).toBeTruthy();
    expect(screen.queryByTestId("session-detail")).toBeNull();
    expect(counters.messageReads + counters.fileReads).toBe(detailReadsAfterUnpair);

    await openCardAndWaitForDetail();
  });

  it("同一主机重连：保守回看板、不自动恢复旧选择；旧 store 已替换（重开同会话为空）", async () => {
    const counters: FetchCounters = { messageReads: 0, fileReads: 0 };
    const sessionsStatus: { value: "ok" | "forbidden" } = { value: "ok" };
    const currentHost = "host-a";

    installSse(() => okSessions([sessionFixture()]));
    installFetch(
      {
        getSessionsStatus: () => sessionsStatus.value,
        getHost: () => hostResponse(currentHost),
      },
      counters
    );
    vi.spyOn(window, "confirm").mockReturnValue(true);
    render(<App />);

    await screen.findByText("proj-shared");
    await screen.findByText("host-a");
    await openCardAndWaitForDetail();
    expect(await screen.findByText("共享会话首条")).toBeTruthy();
    const input = screen.getByTestId("composer-input") as HTMLTextAreaElement;
    await waitFor(() => expect(input.disabled).toBe(false));
    fireEvent.change(input, { target: { value: "A 重连前的草稿" } });
    fireEvent.click(await screen.findByTestId("file-row-0-open"));
    expect(await screen.findByTestId("file-preview")).toBeTruthy();

    await invalidatePairing(sessionsStatus);
    const detailReadsAfterUnpair = counters.messageReads + counters.fileReads;

    await repair("host-a");

    // 同一主机也不自动恢复旧选择；旧 selected 不驱动详情请求
    expect(screen.queryByTestId("session-detail")).toBeNull();
    expect(counters.messageReads + counters.fileReads).toBe(detailReadsAfterUnpair);

    // 旧 store 实例已作废：同 scope 同会话重新打开也不恢复草稿/预览
    await openCardAndWaitForDetail();
    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toBe("");
    expect((await screen.findByTestId("preview-shell")).getAttribute("data-open")).toBe("none");
    expect(screen.queryByTestId("file-preview")).toBeNull();
  });
});
