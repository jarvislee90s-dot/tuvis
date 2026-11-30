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
  resetFirstSeenHostCacheForTests,
  setRemotePreferencesScope,
} from "@/mobile/remote-preferences";
import type { Session, SessionsResponse } from "@/types/session";
import { resetPairingEpochForTests } from "@/mobile/pairing-epoch";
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
const HOST_A = "host-host-a";
const HOST_B = "host-host-b";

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
      // C04：主机身份由 hostId 决定（与 name 同名同平台也要能区分）
      host: { hostId: `host-${name}`, name, platform: "macos", version: "0.4.1" },
      enabledTools: ["claude"],
      installedTools: ["claude"],
    }),
    { status: 200 }
  );
}

interface FetchCounters {
  messageReads: number;
  fileReads: number;
  /** F05 修复轮 1：写请求计数（迟到探针/回执不得在 B 配对后新增） */
  sendWrites: number;
  answerWrites: number;
  probeReads: number;
  archiveReads: number;
  /** 详情入口完整读请求集合（消息/文件/预览/子代理/send-info/卡片探针等） */
  detailReads: number;
  /** 看板会话列表读请求数（归档后刷新/SSE 收尾断言） */
  sessionsReads: number;
}

interface FetchHarnessOptions {
  /** 会话列表响应：ok=200 当前快照；forbidden=403 设备失效 */
  getSessionsStatus: () => "ok" | "forbidden";
  /** host 载荷：正常返回或保持挂起（模拟主机身份晚到/不到） */
  getHost: () => Response | Promise<Response>;
  /** 可挂起的卡片在场探针（A 探针挂起 → B 配对 → 释放） */
  getApproveOptions?: () => Response | Promise<Response>;
  /** 可挂起的问答在场探针（自由作答路径） */
  getQuestion?: () => Response | Promise<Response>;
  /** 可挂起的发送回执（A 发送挂起 → B 配对 → 释放） */
  getSend?: () => Response | Promise<Response>;
  /** 可挂起的历史列表请求（A 迟到 403 → B 已配对时释放） */
  getArchived?: () => Response | Promise<Response>;
  /** 会话列表当前服务端快照（归档后刷新应与服务端一致） */
  getSessions?: () => Session[];
  /** 可挂起的归档写请求（hideSession） */
  getHide?: () => Response | Promise<Response>;
}

function installFetch(options: FetchHarnessOptions, counters: FetchCounters) {
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL) => {
      const url = new URL(String(input), "http://localhost");
      // 详情入口其余读路由（队列/通道/模式等）也计入完整请求集合；未 mock 的保持 404
      if (
        url.pathname.endsWith("/session-queue") ||
        url.pathname.endsWith("/channel") ||
        url.pathname.endsWith("/session-mode")
      ) {
        counters.detailReads += 1;
      }
      if (url.pathname.endsWith("/m/api/v1/host")) return options.getHost();
      if (url.pathname.endsWith("/m/api/v1/sessions")) {
        counters.sessionsReads += 1;
        return options.getSessionsStatus() === "forbidden"
          ? new Response(JSON.stringify({ error: "unpaired" }), { status: 403 })
          : new Response(
              JSON.stringify(okSessions(options.getSessions?.() ?? [sessionFixture()])),
              { status: 200 }
            );
      }
      if (url.pathname.endsWith("/m/api/v1/sessions-archived")) {
        counters.archiveReads += 1;
        if (options.getArchived !== undefined) return options.getArchived();
        return new Response(JSON.stringify({ archived: [], projects: [] }), { status: 200 });
      }
      if (url.pathname.endsWith("/session-messages")) {
        counters.messageReads += 1;
        counters.detailReads += 1;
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
        counters.detailReads += 1;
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
        counters.detailReads += 1;
        return new Response(JSON.stringify({ content: "A 文件内容", mime: "text/plain" }), {
          status: 200,
        });
      }
      if (url.pathname.endsWith("/session-subagents")) {
        counters.detailReads += 1;
        return new Response(JSON.stringify({ subagents: [] }), { status: 200 });
      }
      if (url.pathname.endsWith("/session-send-info")) {
        counters.detailReads += 1;
        return new Response(
          JSON.stringify({ injectable: true, channels: ["tmux"], visibility: "realtime" }),
          { status: 200 }
        );
      }
      if (url.pathname.endsWith("/session-question/answer")) {
        counters.answerWrites += 1;
        return new Response(JSON.stringify({ status: "key_sent", done: true, verified: true }), {
          status: 200,
        });
      }
      if (url.pathname.endsWith("/session-question")) {
        counters.probeReads += 1;
        counters.detailReads += 1;
        if (options.getQuestion !== undefined) return options.getQuestion();
        return new Response(JSON.stringify({ available: false, questions: [] }), { status: 200 });
      }
      if (url.pathname.endsWith("/session-approve-options")) {
        counters.probeReads += 1;
        counters.detailReads += 1;
        if (options.getApproveOptions !== undefined) return options.getApproveOptions();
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
      if (url.pathname.endsWith("/session-send")) {
        counters.sendWrites += 1;
        if (options.getSend !== undefined) return options.getSend();
        return new Response(JSON.stringify({ status: "delivered" }), { status: 200 });
      }
      if (url.pathname.endsWith("/session-close") || url.pathname.endsWith("/session-hide")) {
        if (url.pathname.endsWith("/session-hide") && options.getHide !== undefined) {
          return options.getHide();
        }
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
  resetFirstSeenHostCacheForTests();
  resetPairingEpochForTests();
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
    const counters: FetchCounters = {
      messageReads: 0,
      fileReads: 0,
      sendWrites: 0,
      answerWrites: 0,
      probeReads: 0,
      archiveReads: 0,
      detailReads: 0,
      sessionsReads: 0,
    };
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

    // A：置顶会话（看板偏好按主机槽位隔离）
    fireEvent.click(screen.getByTestId(`pin-claude-${SESSION_ID}`));
    expect(await screen.findByTestId("pinned-section")).toBeTruthy();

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
    // 兼容镜像确实写成（T07 旧 key 仍作镜像；读取侧不再依赖它）
    expect(localStorage.getItem("tuvis-theme")).toBe("light");

    await invalidatePairing(sessionsStatus);
    const detailReadsAfterUnpair = counters.detailReads;

    // 同一地址重新配对主机 B（name/platform 与 A 不同，会话 ID 相同）
    currentHost = "host-b";
    await repair("host-b");

    // B 停在看板：无详情、无任何旧 selected 驱动的详情请求
    expect(screen.queryByTestId("session-detail")).toBeNull();
    expect(counters.detailReads).toBe(detailReadsAfterUnpair);

    // B 不套用 A 的偏好：默认深色、B 槽位为空，host-map 仍属 A
    expect(document.documentElement.classList.contains("dark")).toBe(true);
    expect(localStorage.getItem(remotePreferencesKey(`${origin}|${HOST_B}`))).toBeNull();
    expect(localStorage.getItem(remotePreferencesHostMapKey(origin))).toBe(HOST_A);
    // 置顶也按主机隔离：B 看板没有 A 置顶的分区
    expect(screen.queryByTestId("pinned-section")).toBeNull();

    // 用户主动打开 B 的同一个会话：草稿为空、预览未恢复到 A 的文件
    await openCardAndWaitForDetail();
    const bInput = screen.getByTestId("composer-input") as HTMLTextAreaElement;
    expect(bInput.value).toBe("");
    expect((await screen.findByTestId("preview-shell")).getAttribute("data-open")).toBe("none");
    expect(screen.queryByTestId("file-preview")).toBeNull();
  });

  it("B 的主机身份未到达：停在看板、禁止打开会话且不发详情请求", async () => {
    const counters: FetchCounters = {
      messageReads: 0,
      fileReads: 0,
      sendWrites: 0,
      answerWrites: 0,
      probeReads: 0,
      archiveReads: 0,
      detailReads: 0,
      sessionsReads: 0,
    };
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
    const detailReadsAfterUnpair = counters.detailReads;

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
    expect(counters.detailReads).toBe(detailReadsAfterUnpair);

    // 历史入口与活会话共用身份门：未确认时不发归档读请求，也不进历史页
    fireEvent.click(screen.getByTestId("history-open"));
    await act(async () => {
      await Promise.resolve();
    });
    expect(counters.archiveReads).toBe(0);
    expect(screen.queryByTestId("archive-workspace")).toBeNull();

    // 身份未确认时看板偏好写入只进内存：不新增/改写任何 localStorage 记录
    const storageBefore = Object.keys(localStorage)
      .map((key) => `${key}=${localStorage.getItem(key)}`)
      .sort();
    fireEvent.click(screen.getByTestId("theme-toggle"));
    fireEvent.click(screen.getByTestId("sound-toggle"));
    const storageAfter = Object.keys(localStorage)
      .map((key) => `${key}=${localStorage.getItem(key)}`)
      .sort();
    expect(storageAfter).toEqual(storageBefore);

    // 身份到达后仍不自动恢复，但允许用户打开 B 的会话
    await act(async () => {
      resolveHost?.(hostResponse("host-b"));
      await Promise.resolve();
    });
    expect(await screen.findByText("host-b")).toBeTruthy();
    expect(screen.queryByTestId("session-detail")).toBeNull();
    expect(counters.detailReads).toBe(detailReadsAfterUnpair);

    await openCardAndWaitForDetail();
  });

  it("同一主机重连：保守回看板、不自动恢复旧选择；旧 store 已替换（重开同会话为空）", async () => {
    const counters: FetchCounters = {
      messageReads: 0,
      fileReads: 0,
      sendWrites: 0,
      answerWrites: 0,
      probeReads: 0,
      archiveReads: 0,
      detailReads: 0,
      sessionsReads: 0,
    };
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
    const detailReadsAfterUnpair = counters.detailReads;

    await repair("host-a");

    // 同一主机也不自动恢复旧选择；旧 selected 不驱动详情请求
    expect(screen.queryByTestId("session-detail")).toBeNull();
    expect(counters.detailReads).toBe(detailReadsAfterUnpair);

    // 旧 store 实例已作废：同 scope 同会话重新打开也不恢复草稿/预览
    await openCardAndWaitForDetail();
    expect((screen.getByTestId("composer-input") as HTMLTextAreaElement).value).toBe("");
    expect((await screen.findByTestId("preview-shell")).getAttribute("data-open")).toBe("none");
    expect(screen.queryByTestId("file-preview")).toBeNull();
  });

  it("A 探针挂起 → B 配对 → 释放：不再向 B 发任何写请求", async () => {
    const counters: FetchCounters = {
      messageReads: 0,
      fileReads: 0,
      sendWrites: 0,
      answerWrites: 0,
      probeReads: 0,
      archiveReads: 0,
      detailReads: 0,
      sessionsReads: 0,
    };
    const sessionsStatus: { value: "ok" | "forbidden" } = { value: "ok" };
    let currentHost = "host-a";
    let probePending = false;
    let resolveProbe: ((response: Response) => void) | null = null;
    const pendingProbe = new Promise<Response>((resolve) => {
      resolveProbe = resolve;
    });

    installSse(() => okSessions([sessionFixture()]));
    installFetch(
      {
        getSessionsStatus: () => sessionsStatus.value,
        getHost: () => hostResponse(currentHost),
        getApproveOptions: () =>
          probePending
            ? pendingProbe
            : new Response(
                JSON.stringify({
                  available: false,
                  options: [],
                  verifiedWith: "test",
                  currentVersion: null,
                  drift: false,
                }),
                { status: 200 }
              ),
      },
      counters
    );
    vi.spyOn(window, "confirm").mockReturnValue(true);
    render(<App />);

    await screen.findByText("proj-shared");
    await screen.findByText("host-a");
    await openCardAndWaitForDetail();
    const input = screen.getByTestId("composer-input") as HTMLTextAreaElement;
    await waitFor(() => expect(input.disabled).toBe(false));
    fireEvent.change(input, { target: { value: "A 发送中的草稿" } });
    const probeReadsBeforeSend = counters.probeReads;
    probePending = true;
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() =>
      expect(counters.probeReads).toBeGreaterThanOrEqual(probeReadsBeforeSend + 1)
    );
    expect(counters.sendWrites).toBe(0);

    await invalidatePairing(sessionsStatus);
    currentHost = "host-b";
    await repair("host-b");
    expect(counters.sendWrites).toBe(0);
    const detailReadsBeforeProbeRelease = counters.detailReads;

    // 旧 A 的探针迟到返回（none → 无旧 epoch 校验时会转向 sessionSend）：
    // epoch 已变 → 不得转向 sessionSend/sessionQuestionAnswer
    await act(async () => {
      resolveProbe?.(
        new Response(
          JSON.stringify({
            available: false,
            options: [],
            verifiedWith: "test",
            currentVersion: null,
            drift: false,
          }),
          { status: 200 }
        )
      );
      await Promise.resolve();
    });
    await act(async () => {
      await new Promise((r) => setTimeout(r, 0));
    });
    expect(counters.sendWrites).toBe(0);
    expect(counters.answerWrites).toBe(0);
    expect(counters.detailReads).toBe(detailReadsBeforeProbeRelease);
    expect(screen.queryByTestId("send-receipt-delivered")).toBeNull();
    expect(await screen.findByText("host-b")).toBeTruthy();
  });

  it("A 问答探针挂起 → B 配对 → 释放：不向 B 发 sessionQuestionAnswer", async () => {
    const counters: FetchCounters = {
      messageReads: 0,
      fileReads: 0,
      sendWrites: 0,
      answerWrites: 0,
      probeReads: 0,
      archiveReads: 0,
      detailReads: 0,
      sessionsReads: 0,
    };
    const sessionsStatus: { value: "ok" | "forbidden" } = { value: "ok" };
    let currentHost = "host-a";
    let questionPending = false;
    let resolveQuestion: ((response: Response) => void) | null = null;
    const pendingQuestion = new Promise<Response>((resolve) => {
      resolveQuestion = resolve;
    });

    installSse(() => okSessions([sessionFixture()]));
    installFetch(
      {
        getSessionsStatus: () => sessionsStatus.value,
        getHost: () => hostResponse(currentHost),
        getQuestion: () =>
          questionPending
            ? pendingQuestion
            : new Response(JSON.stringify({ available: false, questions: [] }), { status: 200 }),
      },
      counters
    );
    vi.spyOn(window, "confirm").mockReturnValue(true);
    render(<App />);

    await screen.findByText("proj-shared");
    await screen.findByText("host-a");
    await openCardAndWaitForDetail();
    const input = screen.getByTestId("composer-input") as HTMLTextAreaElement;
    await waitFor(() => expect(input.disabled).toBe(false));
    fireEvent.change(input, { target: { value: "自由作答路径草稿" } });
    const probeReadsBeforeSend = counters.probeReads;
    questionPending = true;
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() =>
      expect(counters.probeReads).toBeGreaterThanOrEqual(probeReadsBeforeSend + 1)
    );

    await invalidatePairing(sessionsStatus);
    currentHost = "host-b";
    await repair("host-b");
    const detailReadsBeforeQuestionRelease = counters.detailReads;

    await act(async () => {
      resolveQuestion?.(
        new Response(
          JSON.stringify({
            available: true,
            answerable: true,
            freeText: true,
            questions: [{ question: "继续吗？", multiSelect: false }],
          }),
          { status: 200 }
        )
      );
      await Promise.resolve();
    });
    await act(async () => {
      await new Promise((r) => setTimeout(r, 0));
    });
    expect(counters.answerWrites).toBe(0);
    expect(counters.sendWrites).toBe(0);
    expect(counters.detailReads).toBe(detailReadsBeforeQuestionRelease);
    expect(screen.queryByTestId("send-receipt-delivered")).toBeNull();
  });

  it("A 发送回执挂起 → B 配对并输入新草稿 → A 迟到成功回执不写 B", async () => {
    const counters: FetchCounters = {
      messageReads: 0,
      fileReads: 0,
      sendWrites: 0,
      answerWrites: 0,
      probeReads: 0,
      archiveReads: 0,
      detailReads: 0,
      sessionsReads: 0,
    };
    const sessionsStatus: { value: "ok" | "forbidden" } = { value: "ok" };
    let currentHost = "host-a";
    let sendPending = false;
    let resolveSend: ((response: Response) => void) | null = null;
    const pendingSend = new Promise<Response>((resolve) => {
      resolveSend = resolve;
    });

    installSse(() => okSessions([sessionFixture()]));
    installFetch(
      {
        getSessionsStatus: () => sessionsStatus.value,
        getHost: () => hostResponse(currentHost),
        getSend: () =>
          sendPending
            ? pendingSend
            : new Response(JSON.stringify({ status: "delivered" }), {
                status: 200,
              }),
      },
      counters
    );
    vi.spyOn(window, "confirm").mockReturnValue(true);
    render(<App />);

    await screen.findByText("proj-shared");
    await screen.findByText("host-a");
    await openCardAndWaitForDetail();
    const input = screen.getByTestId("composer-input") as HTMLTextAreaElement;
    await waitFor(() => expect(input.disabled).toBe(false));
    fireEvent.change(input, { target: { value: "A 发送中的草稿" } });
    sendPending = true;
    fireEvent.click(screen.getByTestId("composer-send"));
    await waitFor(() => expect(counters.sendWrites).toBe(1));

    await invalidatePairing(sessionsStatus);
    currentHost = "host-b";
    await repair("host-b");

    // B 打开同一会话并输入自己的草稿（旧 store 已被替换，B 的输入只落 B 的槽位）
    await openCardAndWaitForDetail();
    const bInput = screen.getByTestId("composer-input") as HTMLTextAreaElement;
    await waitFor(() => expect(bInput.disabled).toBe(false));
    fireEvent.change(bInput, { target: { value: "B 的新草稿" } });
    const detailReadsBeforeReceiptRelease = counters.detailReads;

    await act(async () => {
      resolveSend?.(new Response(JSON.stringify({ status: "delivered" }), { status: 200 }));
      await Promise.resolve();
    });
    await act(async () => {
      await new Promise((r) => setTimeout(r, 0));
    });

    expect(counters.sendWrites).toBe(1); // 只有 A 那一次；B 零写
    expect(counters.detailReads).toBe(detailReadsBeforeReceiptRelease);
    expect(bInput.value).toBe("B 的新草稿");
    expect(screen.queryByTestId("send-receipt-delivered")).toBeNull();
  });

  it("A 的历史 403 迟到 → B 已配对时不得清 B / 回配对页", async () => {
    const counters: FetchCounters = {
      messageReads: 0,
      fileReads: 0,
      sendWrites: 0,
      answerWrites: 0,
      probeReads: 0,
      archiveReads: 0,
      detailReads: 0,
      sessionsReads: 0,
    };
    const sessionsStatus: { value: "ok" | "forbidden" } = { value: "ok" };
    let currentHost = "host-a";
    let archivedPending = false;
    let resolveArchived: ((response: Response) => void) | null = null;
    const pendingArchived = new Promise<Response>((resolve) => {
      resolveArchived = resolve;
    });

    installSse(() => okSessions([sessionFixture()]));
    installFetch(
      {
        getSessionsStatus: () => sessionsStatus.value,
        getHost: () => hostResponse(currentHost),
        getArchived: () =>
          archivedPending
            ? pendingArchived
            : new Response(JSON.stringify({ archived: [], projects: [] }), { status: 200 }),
      },
      counters
    );
    vi.spyOn(window, "confirm").mockReturnValue(true);
    render(<App />);

    await screen.findByText("proj-shared");
    await screen.findByText("host-a");
    archivedPending = true;
    fireEvent.click(screen.getByTestId("history-open"));
    expect(await screen.findByTestId("archive-workspace")).toBeTruthy();

    // A 的历史请求仍挂起时设备失效 → 回配对页 → B 配对
    await invalidatePairing(sessionsStatus);
    currentHost = "host-b";
    await repair("host-b");

    // A 的迟到 403 返回：不得把 B 踢回配对页
    await act(async () => {
      resolveArchived?.(new Response(JSON.stringify({ error: "unpaired" }), { status: 403 }));
      await Promise.resolve();
    });
    await act(async () => {
      await new Promise((r) => setTimeout(r, 0));
    });
    expect(screen.queryByTestId("pin-input")).toBeNull();
    expect(screen.queryByTestId("archive-workspace")).toBeNull();
    expect(screen.getByTestId("board-root")).toBeTruthy();
    expect(await screen.findByText("host-b")).toBeTruthy();
  });

  it("首次 /host 晚到确认同一主机：不打断归档，成功后卡片与服务端一致、SSE 恢复", async () => {
    resetFirstSeenHostCacheForTests();
    resetPairingEpochForTests();
    const counters: FetchCounters = {
      messageReads: 0,
      fileReads: 0,
      sendWrites: 0,
      answerWrites: 0,
      probeReads: 0,
      archiveReads: 0,
      detailReads: 0,
      sessionsReads: 0,
    };
    let resolveHost: ((response: Response) => void) | null = null;
    const pendingHost = new Promise<Response>((resolve) => {
      resolveHost = resolve;
    });
    let resolveHide: ((response: Response) => void) | null = null;
    const pendingHide = new Promise<Response>((resolve) => {
      resolveHide = resolve;
    });
    let serverSessions = [sessionFixture()];

    installSse(() => okSessions(serverSessions));
    installFetch(
      {
        getSessionsStatus: () => "ok",
        getHost: () => pendingHost,
        getSessions: () => serverSessions,
        getHide: () => pendingHide,
      },
      counters
    );
    vi.spyOn(window, "confirm").mockReturnValue(true);
    render(<App />);

    await screen.findByText("proj-shared");
    expect(MockEventSource.instances).toHaveLength(1);
    // 主机身份未到也可发起归档（不依赖身份门）
    fireEvent.click(screen.getByTestId(`card-close-${SESSION_ID}`));
    await waitFor(() => expect(screen.queryByTestId(`card-close-${SESSION_ID}`)).toBeNull());

    // /host 晚到确认同一主机：不得递增 pairing epoch 打断归档
    await act(async () => {
      resolveHost?.(hostResponse("host-a"));
      await Promise.resolve();
    });
    expect(await screen.findByText("host-a")).toBeTruthy();

    // 归档成功：服务端已无该卡 → 刷新后卡片保持移除，SSE 重新建立
    serverSessions = [];
    const sessionsReadsBefore = counters.sessionsReads;
    await act(async () => {
      resolveHide?.(new Response(JSON.stringify({ ok: true }), { status: 200 }));
      await Promise.resolve();
    });
    await waitFor(() => expect(counters.sessionsReads).toBeGreaterThan(sessionsReadsBefore));
    await waitFor(() => expect(MockEventSource.instances.length).toBeGreaterThanOrEqual(2));
    expect(screen.queryByTestId(`card-close-${SESSION_ID}`)).toBeNull();
    expect(screen.queryByTestId(`session-claude-${SESSION_ID}`)).toBeNull();
  });

  it("首次 /host 晚到确认同一主机：归档失败回执能回滚卡片并恢复 SSE", async () => {
    resetFirstSeenHostCacheForTests();
    resetPairingEpochForTests();
    const counters: FetchCounters = {
      messageReads: 0,
      fileReads: 0,
      sendWrites: 0,
      answerWrites: 0,
      probeReads: 0,
      archiveReads: 0,
      detailReads: 0,
      sessionsReads: 0,
    };
    let resolveHost: ((response: Response) => void) | null = null;
    const pendingHost = new Promise<Response>((resolve) => {
      resolveHost = resolve;
    });
    let rejectHide: ((error: Error) => void) | null = null;
    const pendingHide = new Promise<Response>((_resolve, reject) => {
      rejectHide = reject;
    });
    const serverSessions = [sessionFixture()];

    installSse(() => okSessions(serverSessions));
    installFetch(
      {
        getSessionsStatus: () => "ok",
        getHost: () => pendingHost,
        getSessions: () => serverSessions,
        getHide: () => pendingHide,
      },
      counters
    );
    vi.spyOn(window, "confirm").mockReturnValue(true);
    render(<App />);

    await screen.findByText("proj-shared");
    fireEvent.click(screen.getByTestId(`card-close-${SESSION_ID}`));
    await waitFor(() => expect(screen.queryByTestId(`card-close-${SESSION_ID}`)).toBeNull());

    await act(async () => {
      resolveHost?.(hostResponse("host-a"));
      await Promise.resolve();
    });
    expect(await screen.findByText("host-a")).toBeTruthy();

    const sessionsReadsBefore = counters.sessionsReads;
    await act(async () => {
      rejectHide?.(new Error("network down"));
      await Promise.resolve();
    });
    await waitFor(() => expect(screen.getByTestId(`card-close-${SESSION_ID}`)).toBeTruthy());
    await waitFor(() => expect(counters.sessionsReads).toBeGreaterThan(sessionsReadsBefore));
    await waitFor(() => expect(MockEventSource.instances.length).toBeGreaterThanOrEqual(2));
  });
});
