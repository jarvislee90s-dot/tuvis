import { act, cleanup, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  rememberConfirmedHostId,
  resetConfirmedHostIdForTests,
  uploadAttachment,
} from "@/mobile/api";
import { subscribeCodexThread } from "@/mobile/codexIpcApi";
import useCodexThread from "@/mobile/useCodexThread";
import { MockEventSource } from "./eventSourceMock";

const SID = "c04-shared-session";
const HOST_A = "c04-host-a";
const HOST_B = "c04-host-b";
type Identity = { agentType: "codex" | "claude"; expectedHostId: string };
const A: Identity = { agentType: "codex", expectedHostId: HOST_A };

// 目标接口暂未实现：保留现有参数位置，在末尾显式传入页面冻结身份。
// 实施者若采用其他签名，应同步调整此处适配器，不能移除 URL 身份断言。
const uploadForTarget = uploadAttachment as unknown as (
  sid: string,
  file: File,
  signal: AbortSignal | undefined,
  progress: undefined,
  identity: Identity
) => ReturnType<typeof uploadAttachment>;
const subscribeForTarget = subscribeCodexThread as unknown as (
  sid: string,
  state: Parameters<typeof subscribeCodexThread>[1],
  unavailable: () => void,
  identity: Identity
) => () => void;
const useThreadForTarget = useCodexThread as unknown as (
  sid: string,
  enabled: boolean,
  identity: Identity
) => ReturnType<typeof useCodexThread>;

let uploads: URL[];
class FakeXHR {
  upload = { onprogress: null };
  status = 200;
  responseText = JSON.stringify({ path: "/fake/attachment", size: 1 });
  onload: (() => void) | null = null;
  open(_method: string, url: string) {
    uploads.push(new URL(url, "http://localhost"));
  }
  setRequestHeader() {}
  send() {
    this.onload?.();
  }
  abort() {}
}
function assertIdentity(url: URL, identity: Identity) {
  expect(url.searchParams.get("session_id")).toBe(SID);
  expect(url.searchParams.get("agent_type"), "请求缺少或使用错误的 agent_type").toBe(
    identity.agentType
  );
  expect(url.searchParams.get("expected_host_id"), "请求缺少或使用错误的 expected_host_id").toBe(
    identity.expectedHostId
  );
}
function file() {
  return new File(["x"], "draft.txt");
}
function projection() {
  return {
    threadId: "thread",
    revision: 1,
    stale: false,
    availability: "controllable",
    capabilities: {
      send: true,
      state: true,
      command: true,
      permissions: true,
      blockingInput: true,
      interrupt: false,
    },
    runtimeStatus: "idle",
    contentState: "ready",
    messages: [],
    truncated: false,
    pending: [],
    historyToken: "history-a",
  };
}
let requests: URL[];
beforeEach(() => {
  uploads = [];
  requests = [];
  resetConfirmedHostIdForTests();
  MockEventSource.reset();
  vi.stubGlobal("XMLHttpRequest", FakeXHR);
  vi.stubGlobal("EventSource", MockEventSource);
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL) => {
      const url = new URL(String(input), "http://localhost");
      requests.push(url);
      const body = url.pathname.endsWith("/messages")
        ? { status: "end", messages: [], historyToken: "history-a", nextBefore: null }
        : projection();
      return new Response(JSON.stringify(body), { status: 200 });
    })
  );
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  resetConfirmedHostIdForTests();
});

describe("C04 原目标隔离：生产请求入口", () => {
  it("附件上传绑定冻结工具和主机", async () => {
    // 目标：附件只写 A；时序：页面冻结 A 后上传；次数：1 次 POST；用户看到 A 的附件。
    await uploadForTarget(SID, file(), undefined, undefined, A);
    expect(uploads).toHaveLength(1);
    assertIdentity(uploads[0], A);
  });

  it("SSE 订阅绑定冻结工具和主机", () => {
    // 目标：只订阅 A；时序：页面冻结 A 后建流；次数：1 次连接；用户只看到 A 的投影。
    const stop = subscribeForTarget(SID, vi.fn(), vi.fn(), A);
    expect(MockEventSource.instances).toHaveLength(1);
    const url = new URL(MockEventSource.latest().url, "http://localhost");
    stop();
    assertIdentity(url, A);
  });

  it("SSE 降级后的 GET 绑定冻结工具和主机", async () => {
    // 目标：降级读取 A；时序：建流连续三次失败后立即轮询；次数：1 次 GET；用户保留 A 视图。
    vi.useFakeTimers();
    renderHook(() => useThreadForTarget(SID, true, A));
    await act(async () => {
      MockEventSource.latest().fail();
      await vi.advanceTimersByTimeAsync(1000);
      MockEventSource.latest().fail();
      await vi.advanceTimersByTimeAsync(2000);
      MockEventSource.latest().fail();
    });
    expect(requests).toHaveLength(1);
    assertIdentity(requests[0], A);
  });

  it("历史分页绑定冻结工具和主机", async () => {
    // 目标：历史只读 A；时序：A 的首帧落地后加载更早；次数：1 次分页 GET；用户只看到 A 的历史。
    const { result } = renderHook(() => useThreadForTarget(SID, true, A));
    await act(async () => {
      MockEventSource.latest().emit("snapshot", projection());
    });
    await act(async () => {
      await result.current.loadEarlier();
    });
    expect(requests).toHaveLength(1);
    expect(requests[0].pathname).toContain("/messages");
    assertIdentity(requests[0], A);
  });

  it("A 页面冻结后 B 身份晚到，附件、SSE 和读取仍使用 A", async () => {
    // 目标：A 草稿不改目标；时序：冻结 A 后全局确认 B，再上传、建流、刷新；
    // 次数：各 1 次请求；用户的待发附件和读取仍属于 A，绝不落到 B。
    rememberConfirmedHostId(HOST_A);
    const frozen = { ...A };
    rememberConfirmedHostId(HOST_B);
    await uploadForTarget(SID, file(), undefined, undefined, frozen);
    const { result } = renderHook(() => useThreadForTarget(SID, true, frozen));
    await act(async () => {
      await result.current.refresh();
    });
    expect(uploads).toHaveLength(1);
    expect(MockEventSource.instances).toHaveLength(1);
    expect(requests).toHaveLength(1);
    for (const url of [
      uploads[0],
      new URL(MockEventSource.latest().url, "http://localhost"),
      requests[0],
    ]) {
      expect(url.searchParams.get("expected_host_id"), "不得丢失冻结 A 或改用 B").toBe(HOST_A);
      assertIdentity(url, frozen);
    }
  });

  it.each([
    ["codex", "claude"],
    ["claude", "codex"],
  ] as const)("同主机同 SID，工具顺序 %s → %s 时每次上传明确指定工具", async (first, second) => {
    // 目标：工具同 SID 不串台；时序：按两种顺序打开并上传；次数：2 次 POST；各自附件落在所属工具。
    for (const agentType of [first, second]) {
      await uploadForTarget(SID, file(), undefined, undefined, {
        agentType,
        expectedHostId: HOST_A,
      });
    }
    expect(uploads).toHaveLength(2);
    assertIdentity(uploads[0], { agentType: first, expectedHostId: HOST_A });
    assertIdentity(uploads[1], { agentType: second, expectedHostId: HOST_A });
  });
});
