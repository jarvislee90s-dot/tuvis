import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import MessageComposer from "@/mobile/MessageComposer";
import { MockEventSource } from "./eventSourceMock";

const sessionA = "send-info-action-a";
const sessionB = "send-info-action-b";
const originalAction = {
  actionId: "original-server-action-id",
  operation: "send",
  state: "unconfirmed",
  nativeId: "native-message-id",
};
const json = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status });

function setup(
  readActionList: boolean | undefined,
  holdRefresh = false,
  successfulView = false,
  confirmUnknown?: boolean
) {
  const requests: Array<{ sessionId: string; respond: (response: Response) => void }> = [];
  const infoResponses: Array<() => void> = [];
  const verifies: Array<(response: Response) => void> = [];
  const infoCalls: string[] = [];
  const viewCalls: string[] = [];
  const confirmations: string[] = [];
  let capability = readActionList;
  vi.stubGlobal("EventSource", MockEventSource as unknown as typeof EventSource);
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = new URL(String(input), "http://localhost");
      const sessionId =
        url.searchParams.get("session_id") ?? url.searchParams.get("sessionId") ?? "";
      if (
        init?.method === "POST" &&
        url.pathname.endsWith(`/opencode/actions/${originalAction.actionId}/verify`)
      ) {
        return new Promise<Response>((resolve) => verifies.push(resolve));
      }
      if (init?.method === "POST" && url.pathname.endsWith("/confirm-unknown")) {
        confirmations.push(url.pathname);
        return json({ actionId: originalAction.actionId, state: "unknown_confirmed" });
      }
      if (init?.method && init.method !== "GET") throw new Error(`Unexpected write: ${url}`);
      if (url.pathname.endsWith("/session-send-info")) {
        infoCalls.push(sessionId);
        const response = json({
          injectable: false,
          interactionRoute: "opencode_native",
          readCapabilities: {
            ...(capability === undefined ? {} : { readActionList: capability }),
            ...(confirmUnknown === undefined ? {} : { confirmUnknown }),
          },
        });
        if ((holdRefresh && infoCalls.length > 1) || (successfulView && infoCalls.length === 1)) {
          return new Promise<Response>((resolve) => infoResponses.push(() => resolve(response)));
        }
        return response;
      }
      if (url.pathname.endsWith("/opencode/view")) {
        viewCalls.push(sessionId);
        return successfulView
          ? json({
              sessionId,
              bindingToken: "binding-a",
              revision: 1,
              complete: true,
              readCapabilities: {},
              capabilities: {},
              messages: [],
              pending: [],
              inbox: [],
              runtimeState: "ready",
              files: {},
              route: "opencode_native",
            })
          : json({ error: "OC_BINDING_STALE", reasonCode: "OC_BINDING_STALE" }, 409);
      }
      if (url.pathname.endsWith("/opencode/actions")) {
        return new Promise<Response>((respond) => requests.push({ sessionId, respond }));
      }
      if (url.pathname.endsWith("/channel")) return json({ via: "lan", limited: false });
      throw new Error(`Unexpected request: ${url}`);
    })
  );
  return {
    requests,
    verifies,
    infoCalls,
    infoResponses,
    viewCalls,
    confirmations,
    setCapability: (value: boolean) => {
      capability = value;
    },
  };
}

beforeEach(() => {
  sessionStorage.clear();
  MockEventSource.reset();
});
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe("view 409 时 send-info 的确认未知能力", () => {
  it.each([true, false, undefined])("能力为 %s 时按入场能力控制死代际归档", async (capability) => {
    const mock = setup(true, false, false, capability);
    vi.spyOn(window, "confirm").mockReturnValue(true);
    render(<MessageComposer session={{ id: sessionA, agentType: "opencode" }} />);
    await screen.findByTestId("native-load-error");
    await waitFor(() => expect(mock.requests).toHaveLength(1));
    await act(async () =>
      mock.requests[0].respond(
        json([{ ...originalAction, state: "acknowledged", runtimeDead: true }])
      )
    );
    expect(await screen.findByTestId("native-action-verify")).toBeEnabled();
    if (capability === true) {
      const button = await screen.findByTestId("native-action-confirm-unknown");
      expect(button).toHaveAttribute("data-action-id", originalAction.actionId);
      fireEvent.click(button);
      await waitFor(() =>
        expect(mock.confirmations).toEqual([
          `/m/api/v1/opencode/actions/${originalAction.actionId}/confirm-unknown`,
        ])
      );
    } else {
      expect(screen.queryByTestId("native-action-confirm-unknown")).toBeNull();
      expect(mock.confirmations).toEqual([]);
    }
  });
});

describe("send-info 动作清单读取能力", () => {
  it("首次视图失败时明确允许读取可恢复服务端原动作 ID", async () => {
    const mock = setup(true);
    render(<MessageComposer session={{ id: sessionA, agentType: "opencode" }} />);
    await waitFor(() => expect(mock.viewCalls).toContain(sessionA));
    await waitFor(() => expect(mock.requests.map((r) => r.sessionId)).toContain(sessionA));
    await act(async () => mock.requests[0].respond(json([originalAction])));
    expect(screen.getByTestId("native-action-anchor")).toHaveAttribute(
      "data-action-id",
      originalAction.actionId
    );
  });

  it.each([undefined, false])("首次视图失败且能力为 %s 时不请求清单", async (capability) => {
    const mock = setup(capability);
    render(<MessageComposer session={{ id: sessionA, agentType: "opencode" }} />);
    await waitFor(() => expect(mock.infoCalls).toContain(sessionA));
    await waitFor(() => expect(mock.viewCalls).toContain(sessionA));
    await act(async () => {});
    expect(mock.requests).toHaveLength(0);
  });

  it("切换会话后旧会话的清单迟到不会覆盖新会话", async () => {
    const mock = setup(true);
    const panel = render(<MessageComposer session={{ id: sessionA, agentType: "opencode" }} />);
    await waitFor(() => expect(mock.requests.some((r) => r.sessionId === sessionA)).toBe(true));
    panel.rerender(<MessageComposer session={{ id: sessionB, agentType: "opencode" }} />);
    await waitFor(() => expect(mock.requests.some((r) => r.sessionId === sessionB)).toBe(true));
    const requestA = mock.requests.find((r) => r.sessionId === sessionA)!;
    const requestB = mock.requests.find((r) => r.sessionId === sessionB)!;
    await act(async () => requestB.respond(json([{ ...originalAction, actionId: "action-b" }])));
    await act(async () => requestA.respond(json([originalAction])));
    expect(
      screen.getAllByTestId("native-action-anchor").map((row) => row.dataset.actionId)
    ).toEqual(["action-b"]);
  });

  it("能力重新开放后旧清单迟到不能覆盖新清单", async () => {
    const mock = setup(true, true);
    const onSendGate = vi.fn();
    const composer = (signal: number) => (
      <MessageComposer
        session={{ id: sessionA, agentType: "opencode" }}
        refreshSendInfoSignal={signal}
        onSendGate={onSendGate}
      />
    );
    const panel = render(composer(0));
    await waitFor(() => expect(mock.requests).toHaveLength(1));
    mock.setCapability(false);
    panel.rerender(composer(1));
    await waitFor(() => expect(mock.infoResponses).toHaveLength(1));
    let calls = onSendGate.mock.calls.length;
    await act(async () => {
      mock.infoResponses[0]();
      await waitFor(() => expect(onSendGate.mock.calls.length).toBeGreaterThan(calls));
    });
    mock.setCapability(true);
    panel.rerender(composer(2));
    await waitFor(() => expect(mock.infoResponses).toHaveLength(2));
    calls = onSendGate.mock.calls.length;
    await act(async () => {
      mock.infoResponses[1]();
      await waitFor(() => expect(onSendGate.mock.calls.length).toBeGreaterThan(calls));
    });
    await waitFor(() => expect(mock.requests).toHaveLength(2));
    await act(async () => mock.requests[1].respond(json([])));
    await act(async () => mock.requests[0].respond(json([originalAction])));
    expect(screen.queryByTestId("native-action-anchor")).toBeNull();
  });

  it("能力关闭再开放后旧核对迟到不能覆盖新清单", async () => {
    const mock = setup(true, true);
    const onSendGate = vi.fn();
    const composer = (signal: number) => (
      <MessageComposer
        session={{ id: sessionA, agentType: "opencode" }}
        refreshSendInfoSignal={signal}
        onSendGate={onSendGate}
      />
    );
    const panel = render(composer(0));
    await waitFor(() => expect(mock.requests).toHaveLength(1));
    const deadAction = { ...originalAction, state: "acknowledged", runtimeDead: true };
    await act(async () => mock.requests[0].respond(json([deadAction])));
    fireEvent.click(screen.getByTestId("native-action-verify"));
    await waitFor(() => expect(mock.verifies).toHaveLength(1));
    mock.setCapability(false);
    panel.rerender(composer(1));
    await waitFor(() => expect(mock.infoResponses).toHaveLength(1));
    let calls = onSendGate.mock.calls.length;
    await act(async () => {
      mock.infoResponses[0]();
      await waitFor(() => expect(onSendGate.mock.calls.length).toBeGreaterThan(calls));
    });
    mock.setCapability(true);
    panel.rerender(composer(2));
    await waitFor(() => expect(mock.infoResponses).toHaveLength(2));
    calls = onSendGate.mock.calls.length;
    await act(async () => {
      mock.infoResponses[1]();
      await waitFor(() => expect(onSendGate.mock.calls.length).toBeGreaterThan(calls));
    });
    await waitFor(() => expect(mock.requests).toHaveLength(2));
    await act(async () => mock.requests[1].respond(json([{ ...deadAction, runtimeDead: false }])));
    expect(screen.queryByTestId("native-action-anchor")).toBeNull();
    await act(async () => mock.verifies[0](json(deadAction)));
    expect(screen.queryByTestId("native-action-anchor")).toBeNull();
  });

  it("成功视图缺少清单能力时不采用 send-info 的 true", async () => {
    const mock = setup(true, false, true);
    const onSnapshot = vi.fn();
    const onSendGate = vi.fn();
    render(
      <MessageComposer
        session={{ id: sessionA, agentType: "opencode" }}
        onNativeSnapshot={onSnapshot}
        onSendGate={onSendGate}
      />
    );
    await waitFor(() => expect(onSnapshot).toHaveBeenCalled());
    await waitFor(() => expect(mock.infoResponses).toHaveLength(1));
    await act(async () => {
      mock.infoResponses[0]();
      await waitFor(() => expect(onSendGate).toHaveBeenCalled());
    });
    expect(mock.requests).toHaveLength(0);
  });

  it("能力撤销后在途清单迟到不会恢复动作行", async () => {
    const mock = setup(true, true);
    const onSendGate = vi.fn();
    const panel = render(
      <MessageComposer
        session={{ id: sessionA, agentType: "opencode" }}
        refreshSendInfoSignal={0}
        onSendGate={onSendGate}
      />
    );
    await waitFor(() => expect(mock.requests.some((r) => r.sessionId === sessionA)).toBe(true));
    mock.setCapability(false);
    panel.rerender(
      <MessageComposer
        session={{ id: sessionA, agentType: "opencode" }}
        refreshSendInfoSignal={1}
        onSendGate={onSendGate}
      />
    );
    await waitFor(() => expect(mock.infoResponses).toHaveLength(1));
    const previousGateCalls = onSendGate.mock.calls.length;
    // 回调证明刷新响应已解析；act 完成后 React 已提交响应及面板 effect。
    await act(async () => {
      mock.infoResponses[0]();
      await waitFor(() => expect(onSendGate.mock.calls.length).toBeGreaterThan(previousGateCalls));
    });
    await act(async () => mock.requests[0].respond(json([originalAction])));
    expect(screen.queryByTestId("native-action-anchor")).toBeNull();
  });
});
