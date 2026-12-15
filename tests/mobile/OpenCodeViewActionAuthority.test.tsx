import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import MessageComposer from "@/mobile/MessageComposer";
import {
  ACTION_ANCHOR_CHANGED_EVENT,
  addActionAnchor,
  readActionAnchors,
  resetActionAnchorMemoryForTests,
} from "@/mobile/opencodeActionAnchors";
import { MockEventSource } from "./eventSourceMock";

const sessionId = "view-authority-session";
const localId = "local-anchor-id";
const serverId = "server-action-id";
const json = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status });
const serverAction = { actionId: serverId, operation: "send", state: "unconfirmed" };

function view(readActionList: boolean | undefined) {
  return {
    sessionId,
    bindingToken: "binding-view",
    revision: 1,
    complete: true,
    readCapabilities: readActionList === undefined ? {} : { readActionList },
    capabilities: {},
    messages: [],
    pending: [],
    inbox: [],
    runtimeState: "ready",
    files: {},
    route: "opencode_native",
  };
}

function setup(readActionList: boolean) {
  const views: Array<(response: Response) => void> = [];
  const lists: Array<(response: Response) => void> = [];
  const onSendGate = vi.fn();
  const onSnapshot = vi.fn();
  vi.stubGlobal("EventSource", MockEventSource as unknown as typeof EventSource);
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = new URL(String(input), "http://localhost");
      if (init?.method && init.method !== "GET") throw new Error(`Unexpected write: ${url}`);
      if (url.pathname.endsWith("/session-send-info"))
        return json({
          injectable: false,
          interactionRoute: "opencode_native",
          readCapabilities: { readActionList },
        });
      if (url.pathname.endsWith("/opencode/view"))
        return new Promise<Response>((resolve) => views.push(resolve));
      if (url.pathname.endsWith("/opencode/actions"))
        return new Promise<Response>((resolve) => lists.push(resolve));
      if (url.pathname.endsWith("/channel")) return json({ via: "lan", limited: false });
      throw new Error(`Unexpected request: ${url}`);
    })
  );
  render(
    <MessageComposer
      session={{ id: sessionId, agentType: "opencode" }}
      onSendGate={onSendGate}
      onNativeSnapshot={onSnapshot}
    />
  );
  return { views, lists, onSendGate, onSnapshot };
}

async function failView(mock: ReturnType<typeof setup>) {
  await waitFor(() => expect(mock.views).toHaveLength(1));
  await act(async () => mock.views[0](json({ error: "unavailable" }, 503)));
  await screen.findByTestId("native-retry");
}

async function retryWithView(mock: ReturnType<typeof setup>, readActionList: boolean | undefined) {
  fireEvent.click(screen.getByTestId("native-retry"));
  await waitFor(() => expect(mock.views).toHaveLength(2));
  await act(async () => {
    mock.views[1](json(view(readActionList)));
    await waitFor(() => expect(mock.onSnapshot).toHaveBeenCalled());
  });
}

beforeEach(() => {
  sessionStorage.clear();
  resetActionAnchorMemoryForTests();
  MockEventSource.reset();
});
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  resetActionAnchorMemoryForTests();
});

describe("OpenCode 清单的 view 权威", () => {
  it("视图尚在途时 send-info true 不请求，明确失败后才回退", async () => {
    const mock = setup(true);
    await waitFor(() => expect(mock.views).toHaveLength(1));
    await waitFor(() => expect(mock.onSendGate).toHaveBeenCalled());
    expect(mock.lists).toHaveLength(0);
    await failView(mock);
    await waitFor(() => expect(mock.lists).toHaveLength(1));
  });

  it.each([false, undefined])(
    "视图成功且能力为 %s 时清除服务端清单和错误但保留本地锚",
    async (capability) => {
      addActionAnchor(sessionId, { actionId: localId, kind: "answer", targetId: "question-1" });
      const mock = setup(true);
      await failView(mock);
      await waitFor(() => expect(mock.lists).toHaveLength(1));
      await act(async () => mock.lists[0](json([serverAction])));
      expect(
        screen.getAllByTestId("native-action-anchor").map((row) => row.dataset.actionId)
      ).toContain(serverId);
      act(() =>
        window.dispatchEvent(
          new CustomEvent(ACTION_ANCHOR_CHANGED_EVENT, { detail: { sessionId } })
        )
      );
      await waitFor(() => expect(mock.lists).toHaveLength(2));
      await act(async () => mock.lists[1](json({ error: "unavailable" }, 503)));
      expect(screen.getByTestId("native-action-list-error")).toBeTruthy();
      await retryWithView(mock, capability);
      const ids = screen.getAllByTestId("native-action-anchor").map((row) => row.dataset.actionId);
      expect(ids).toContain(localId);
      expect(ids).not.toContain(serverId);
      expect(screen.queryByTestId("native-action-list-error")).toBeNull();
      expect(readActionAnchors(sessionId).map((anchor) => anchor.actionId)).toContain(localId);
    }
  );

  it.each([false, undefined])("视图成功且能力为 %s 时清除清单读取错误", async (capability) => {
    const mock = setup(true);
    await failView(mock);
    await waitFor(() => expect(mock.lists).toHaveLength(1));
    await act(async () => mock.lists[0](json({ error: "unavailable" }, 503)));
    expect(screen.getByTestId("native-action-list-error")).toBeTruthy();
    await retryWithView(mock, capability);
    expect(screen.queryByTestId("native-action-list-error")).toBeNull();
  });

  it("send-info false 后成功视图 true 重新允许读取清单", async () => {
    const mock = setup(false);
    await failView(mock);
    await waitFor(() => expect(mock.onSendGate).toHaveBeenCalled());
    expect(mock.lists).toHaveLength(0);
    await retryWithView(mock, true);
    await waitFor(() => expect(mock.lists).toHaveLength(1));
    await act(async () => mock.lists[0](json([serverAction])));
    expect(screen.getByTestId("native-action-anchor")).toHaveAttribute("data-action-id", serverId);
  });
});
