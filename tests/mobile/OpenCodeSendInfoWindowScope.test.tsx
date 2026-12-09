import { act, cleanup, render, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import MessageComposer from "@/mobile/MessageComposer";
import { MockEventSource } from "./eventSourceMock";

const sessionId = "same-session-window-scope";
const json = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status });

type Request = { window: string | null; respond: (response: Response) => void };
function setup() {
  const requests: Request[] = [];
  const onSendGate = vi.fn();
  vi.stubGlobal("EventSource", MockEventSource as unknown as typeof EventSource);
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = new URL(String(input), "http://localhost");
      if (init?.method && init.method !== "GET") throw new Error(`Unexpected write: ${url}`);
      if (url.pathname.endsWith("/session-send-info")) {
        return new Promise<Response>((respond) =>
          requests.push({ window: url.searchParams.get("windowIdentity"), respond })
        );
      }
      if (url.pathname.endsWith("/opencode/view")) return json({ error: "unavailable" }, 503);
      if (url.pathname.endsWith("/channel")) return json({ via: "lan", limited: false });
      throw new Error(`Unexpected request: ${url}`);
    })
  );
  const composer = (windowIdentity: string, signal = 0) => (
    <MessageComposer
      session={{ id: sessionId, agentType: "opencode", windowIdentity }}
      refreshSendInfoSignal={signal}
      onSendGate={onSendGate}
    />
  );
  const panel = render(composer("A"));
  return { requests, onSendGate, composer, panel };
}

const info = (allowed: boolean) =>
  json({
    injectable: allowed,
    reasonCode: allowed ? null : "capability_unavailable",
    interactionRoute: "opencode_native",
    readCapabilities: { readActionList: false },
  });

beforeEach(() => {
  sessionStorage.clear();
  MockEventSource.reset();
});
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

describe("MessageComposer send-info 窗口作用域", () => {
  it("同会话切换窗口后首次请求 A 迟到不覆盖窗口 B", async () => {
    const mock = setup();
    await waitFor(() => expect(mock.requests.map((r) => r.window)).toEqual(["A"]));
    mock.panel.rerender(mock.composer("B"));
    await waitFor(() => expect(mock.requests.map((r) => r.window)).toEqual(["A", "B"]));
    await act(async () => mock.requests[1].respond(info(false)));
    expect(mock.onSendGate.mock.calls).toEqual([[false]]);
    await act(async () => mock.requests[0].respond(info(true)));
    expect(mock.onSendGate.mock.calls).toEqual([[false]]);
  });

  it("同会话切换窗口后刷新请求 A 迟到不覆盖窗口 B", async () => {
    const mock = setup();
    await waitFor(() => expect(mock.requests).toHaveLength(1));
    await act(async () => mock.requests[0].respond(info(true)));
    expect(mock.onSendGate.mock.calls).toEqual([[true]]);
    mock.panel.rerender(mock.composer("A", 1));
    await waitFor(() => expect(mock.requests.map((r) => r.window)).toEqual(["A", "A"]));
    mock.panel.rerender(mock.composer("B", 1));
    await waitFor(() => expect(mock.requests.map((r) => r.window)).toEqual(["A", "A", "B"]));
    await act(async () => mock.requests[2].respond(info(false)));
    expect(mock.onSendGate.mock.calls).toEqual([[true], [false]]);
    await act(async () => mock.requests[1].respond(info(true)));
    expect(mock.onSendGate.mock.calls).toEqual([[true], [false]]);
  });

  it("窗口切换与刷新信号同拍时只请求一次 B 并接受 B 响应", async () => {
    const mock = setup();
    await waitFor(() => expect(mock.requests).toHaveLength(1));
    await act(async () => mock.requests[0].respond(info(true)));
    mock.panel.rerender(mock.composer("B", 1));
    await waitFor(() => expect(mock.requests.some((r) => r.window === "B")).toBe(true));
    expect(mock.requests.map((r) => r.window)).toEqual(["A", "B"]);
    await act(async () => mock.requests[1].respond(info(false)));
    expect(mock.onSendGate.mock.calls).toEqual([[true], [false]]);
  });
});
