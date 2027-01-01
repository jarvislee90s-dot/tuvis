import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import OpenCodeNativePanel from "@/mobile/OpenCodeNativePanel";
import { readActionAnchors, resetActionAnchorMemoryForTests } from "@/mobile/opencodeActionAnchors";
import { MockEventSource } from "./eventSourceMock";

const session = "verify-after-confirm-race";
const key = `tuvis.opencodeNative.action.${session}.window.window-a`;
let actionId: string;
let verifyUrls: string[];
let confirmUrls: string[];
let releaseVerify: (response: Response) => void;
let verifyResult: Promise<Response>;

beforeEach(() => {
  sessionStorage.clear();
  resetActionAnchorMemoryForTests();
  MockEventSource.reset();
  actionId = "";
  verifyUrls = [];
  confirmUrls = [];
  verifyResult = new Promise((resolve) => {
    releaseVerify = resolve;
  });
  vi.spyOn(window, "confirm").mockReturnValue(true);
  vi.stubGlobal("EventSource", MockEventSource);
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (init?.method === "POST" && url.endsWith("/verify")) {
        verifyUrls.push(url);
        return verifyResult;
      }
      if (init?.method === "POST" && url.endsWith("/confirm-unknown")) {
        confirmUrls.push(url);
        return Response.json({ actionId, state: "unknown_confirmed" });
      }
      if (
        init?.method === "POST" &&
        new URL(url, "http://localhost").pathname.endsWith("/opencode/actions")
      ) {
        actionId = JSON.parse(String(init.body)).actionId;
        return Response.json({ actionId, state: "unconfirmed" });
      }
      if (url.includes("/opencode/view"))
        return Response.json({
          sessionId: session,
          bindingToken: "race-binding",
          revision: 1,
          complete: true,
          readCapabilities: { confirmUnknown: true },
          capabilities: { send: { allowed: true, evidence: "prompt", reasonCode: null } },
          operationDecisions: {
            send: { compatibility: "supported", allowed: true, reasonCode: null },
          },
          messages: [],
          pending: [],
          inbox: [],
          runtimeState: "ready",
          files: {},
          route: "opencode_native",
          routeReasonCode: null,
        });
      if (url.includes("/opencode/agents"))
        return Response.json({ current: "build", options: [{ id: "build", name: "Build" }] });
      if (url.includes("/opencode/outbox"))
        return Response.json({ sessionId: session, revision: 0, paused: false, items: [] });
      if (url.includes("/opencode/actions?")) return Response.json([]);
      if (url.includes("/opencode/actions/"))
        return Response.json({ actionId, state: "unknown_confirmed" });
      throw new Error(`Unexpected request: ${url}`);
    })
  );
});

afterEach(() => {
  cleanup();
  sessionStorage.clear();
  resetActionAnchorMemoryForTests();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

it("归档先于无理由核对返回时旧结果不能复活发送锚或锁住切窗和重挂", async () => {
  const panel = render(<OpenCodeNativePanel sessionId={session} windowIdentity="window-a" />);
  fireEvent.change(await screen.findByTestId("native-input"), { target: { value: "动作 A" } });
  fireEvent.click(screen.getByTestId("native-send"));
  await screen.findByTestId("native-receipt-unconfirmed");
  const actionA = actionId;
  expect(actionA).toBeTruthy();
  fireEvent.click(screen.getByTestId("native-verify"));
  await waitFor(() => expect(verifyUrls).toHaveLength(1));
  expect(verifyUrls[0]).toContain(`/${actionA}/verify`);
  fireEvent.click(screen.getByTestId("native-confirm-unknown"));
  await screen.findByTestId("native-receipt-unknown-confirmed");
  expect(confirmUrls).toHaveLength(1);
  expect(confirmUrls[0]).toContain(`/${actionA}/confirm-unknown`);
  expect(sessionStorage.getItem(key)).toBeNull();

  await act(async () => releaseVerify(Response.json({ actionId: actionA, state: "not_sent" })));
  expect(sessionStorage.getItem(key)).toBeNull();
  expect(readActionAnchors(session).some((anchor) => anchor.actionId === actionA)).toBe(false);
  fireEvent.change(screen.getByTestId("native-input"), { target: { value: "新消息" } });
  expect(screen.getByTestId("native-send")).toBeEnabled();

  panel.rerender(<OpenCodeNativePanel sessionId={session} windowIdentity="window-b" />);
  fireEvent.change(await screen.findByTestId("native-input"), { target: { value: "新消息" } });
  await waitFor(() => expect(screen.getByTestId("native-send")).toBeEnabled());
  panel.unmount();
  render(<OpenCodeNativePanel sessionId={session} windowIdentity="window-a" />);
  fireEvent.change(await screen.findByTestId("native-input"), { target: { value: "新消息" } });
  await waitFor(() => expect(screen.getByTestId("native-send")).toBeEnabled());
  expect(sessionStorage.getItem(key)).toBeNull();
});
