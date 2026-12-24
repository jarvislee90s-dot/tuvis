import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import OpenCodeNativePanel from "@/mobile/OpenCodeNativePanel";
import { readActionAnchors, resetActionAnchorMemoryForTests } from "@/mobile/opencodeActionAnchors";
import { MockEventSource } from "./eventSourceMock";
import { expectReceipt, panelReceiptKind } from "./receiptState";

let sequence = 0;
let session: string;
let key: string;
let binding: "A" | "B";
let actionId: string;
let verifies: Array<(response: Response) => void>;
let confirms: Array<(response: Response) => void>;

beforeEach(() => {
  session = `concurrent-verify-binding-regression-${++sequence}`;
  key = `tuvis.opencodeNative.action.${session}.window.window-a`;
  sessionStorage.clear();
  resetActionAnchorMemoryForTests();
  MockEventSource.reset();
  binding = "A";
  actionId = "";
  verifies = [];
  confirms = [];
  vi.spyOn(window, "confirm").mockReturnValue(true);
  vi.stubGlobal("EventSource", MockEventSource);
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (init?.method === "POST" && url.endsWith("/verify"))
        return new Promise<Response>((resolve) => verifies.push(resolve));
      if (init?.method === "POST" && url.endsWith("/confirm-unknown"))
        return new Promise<Response>((resolve) => confirms.push(resolve));
      if (
        init?.method === "POST" &&
        new URL(url, "http://localhost").pathname.endsWith("/opencode/actions")
      ) {
        actionId = JSON.parse(String(init.body)).actionId;
        return Response.json({ actionId, state: "unconfirmed" });
      }
      if (url.includes("/opencode/view")) {
        const expected = new Headers(init?.headers).get("X-OpenCode-Expected-Binding");
        if (expected && expected !== `binding-${binding}`)
          return Response.json({ error: "OC_BINDING_STALE" }, { status: 409 });
        return Response.json({
          sessionId: session,
          bindingToken: `binding-${binding}`,
          revision: binding === "A" ? 1 : 2,
          complete: true,
          readCapabilities: { confirmUnknown: true, readActionList: true },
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
      }
      if (url.includes("/opencode/agents"))
        return Response.json({ current: "build", options: [{ id: "build", name: "Build" }] });
      if (url.includes("/opencode/outbox"))
        return Response.json({ sessionId: session, revision: 0, paused: false, items: [] });
      if (url.includes("/opencode/actions?")) return Response.json([]);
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

async function sendA() {
  fireEvent.change(await screen.findByTestId("native-input"), { target: { value: "A 消息" } });
  await waitFor(() => expect(screen.getByTestId("native-send")).toBeEnabled());
  fireEvent.click(screen.getByTestId("native-send"));
  await screen.findByTestId("native-receipt-unconfirmed");
  expect(actionId).toBeTruthy();
}

it("重挂自动核对迟于手动确认返回未确认时不复活锚", async () => {
  const panel = render(<OpenCodeNativePanel sessionId={session} windowIdentity="window-a" />);
  await sendA();
  const original = actionId;
  panel.unmount();
  render(<OpenCodeNativePanel sessionId={session} windowIdentity="window-a" />);
  await waitFor(() => expect(verifies).toHaveLength(1));
  fireEvent.click(await screen.findByTestId("native-recovery-verify"));
  await waitFor(() => expect(verifies).toHaveLength(2));
  await act(async () => verifies[1](Response.json({ actionId: original, state: "confirmed" })));
  await expectReceipt("confirmed");
  expect(sessionStorage.getItem(key)).toBeNull();
  await act(async () => verifies[0](Response.json({ actionId: original, state: "unconfirmed" })));
  expect(sessionStorage.getItem(key)).toBeNull();
  expect(readActionAnchors(session).some((anchor) => anchor.actionId === original)).toBe(false);
  expect(panelReceiptKind()).toBe("confirmed"); // 迟到 unconfirmed 不覆盖已收敛回执
});

it.each(["confirm-success", "confirm-failure", "verify-success", "verify-failure"] as const)(
  "同 SID 换绑后旧 %s 回执不污染新绑定",
  async (result) => {
    render(<OpenCodeNativePanel sessionId={session} windowIdentity="window-a" />);
    await sendA();
    const original = actionId;
    const isConfirm = result.startsWith("confirm");
    fireEvent.click(screen.getByTestId(isConfirm ? "native-confirm-unknown" : "native-verify"));
    await waitFor(() => expect(isConfirm ? confirms : verifies).toHaveLength(1));
    binding = "B";
    act(() => MockEventSource.latest().emit("revision", "2"));
    await waitFor(() => expect(MockEventSource.latest().url).toContain("binding-B"));
    fireEvent.change(await screen.findByTestId("native-input"), { target: { value: "B 草稿" } });
    const beforeAnchor = sessionStorage.getItem(key);
    const release = (isConfirm ? confirms : verifies)[0];
    const response = result.endsWith("failure")
      ? Response.json({ error: "unavailable" }, { status: 503 })
      : Response.json({ actionId: original, state: isConfirm ? "unknown_confirmed" : "confirmed" });
    await act(async () => release(response));
    expect(screen.getByTestId("native-input")).toHaveValue("B 草稿");
    expect(panelReceiptKind()).not.toBe("confirmed");
    expect(screen.queryByTestId("native-receipt-unknown-confirmed")).toBeNull();
    expect(screen.queryByTestId("native-confirm-unknown-error")).toBeNull();
    expect(screen.queryByTestId("native-verify-failed")).toBeNull();
    if (result.endsWith("failure")) expect(sessionStorage.getItem(key)).toBe(beforeAnchor);
  }
);
