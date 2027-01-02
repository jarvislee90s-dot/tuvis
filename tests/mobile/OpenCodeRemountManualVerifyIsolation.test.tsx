import { cleanup, fireEvent, render, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import OpenCodeNativePanel from "@/mobile/OpenCodeNativePanel";
import { resetActionAnchorMemoryForTests } from "@/mobile/opencodeActionAnchors";
import { MockEventSource } from "./eventSourceMock";
import { expectReceipt, panelReceiptKind } from "./receiptState";

const session = "manual-verify-remount-isolation";
const key = (window: string) => `tuvis.opencodeNative.action.${session}.window.${window}`;

beforeEach(() => {
  sessionStorage.clear();
  resetActionAnchorMemoryForTests();
  MockEventSource.reset();
  vi.stubGlobal("EventSource", MockEventSource);
});

afterEach(() => {
  cleanup();
  sessionStorage.clear();
  resetActionAnchorMemoryForTests();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

it.each(["failed", "unconfirmed"] as const)(
  "重挂自动核对%s后，手动核对原动作确认并隔离其他窗口",
  async (automaticResult) => {
    const sends: string[] = [];
    const verifies: string[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        if (
          new URL(url, "http://localhost").pathname.endsWith("/opencode/actions") &&
          init?.method === "POST"
        ) {
          const id = JSON.parse(String(init.body)).actionId;
          sends.push(id);
          return Response.json({ actionId: id, state: "unconfirmed" });
        }
        const verify = new URL(url, "http://localhost").pathname.match(
          /\/opencode\/actions\/([^/]+)\/verify$/
        );
        if (verify && init?.method === "POST") {
          const id = decodeURIComponent(verify[1]);
          verifies.push(id);
          if (verifies.length === 1 && automaticResult === "failed") {
            return new Response("unavailable", { status: 503 });
          }
          return Response.json({
            actionId: id,
            state: verifies.length === 1 ? "unconfirmed" : "confirmed",
          });
        }
        if (url.includes("/opencode/view")) {
          const identity = new URL(url, "http://localhost").searchParams.get("windowIdentity");
          return Response.json({
            sessionId: session,
            bindingToken: `binding-${identity}`,
            revision: 1,
            complete: true,
            capabilities: { send: { allowed: true, evidence: "prompt", reasonCode: null } },
            operationDecisions: {
              send: { compatibility: "supported", allowed: true, reasonCode: null },
            },
            readCapabilities: { readActionList: true },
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

    const a = render(<OpenCodeNativePanel sessionId={session} windowIdentity="a" />);
    fireEvent.change(await within(a.container).findByTestId("native-input"), {
      target: { value: "A 的消息" },
    });
    fireEvent.click(within(a.container).getByTestId("native-send"));
    await within(a.container).findByTestId("native-receipt-unconfirmed");
    expect(sends).toHaveLength(1);
    const originalId = sends[0];
    expect(sessionStorage.getItem(key("a"))).toBe(originalId);
    a.unmount();

    const b = render(<OpenCodeNativePanel sessionId={session} windowIdentity="b" />);
    const bInput = await within(b.container).findByTestId("native-input");
    fireEvent.change(bInput, { target: { value: "B 的草稿" } });
    await waitFor(() => expect(within(b.container).getByTestId("native-send")).toBeEnabled());

    const remounted = render(<OpenCodeNativePanel sessionId={session} windowIdentity="a" />);
    await waitFor(() => expect(verifies).toEqual([originalId]));
    const manual = await within(remounted.container).findByTestId(
      automaticResult === "unconfirmed" ? "native-verify" : "native-recovery-verify"
    );
    await waitFor(() => expect(manual).toBeEnabled());
    expect(sessionStorage.getItem(key("a"))).toBe(originalId);
    fireEvent.click(manual);
    await waitFor(() => expect(verifies).toEqual([originalId, originalId]));
    await waitFor(() => expect(sessionStorage.getItem(key("a"))).toBeNull());
    expect(await expectReceipt("confirmed", remounted.container)).toBeVisible();
    expect(bInput).toHaveValue("B 的草稿");
    expect(within(b.container).getByTestId("native-send")).toBeEnabled();
    expect(panelReceiptKind(b.container)).not.toBe("confirmed");
    expect(sessionStorage.getItem(key("b"))).toBeNull();
    expect(sends).toEqual([originalId]);
  }
);
