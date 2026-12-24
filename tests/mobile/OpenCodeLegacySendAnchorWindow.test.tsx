import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import OpenCodeNativePanel from "@/mobile/OpenCodeNativePanel";
import { MockEventSource } from "./eventSourceMock";

const sessionId = "legacy-anchor-window-session";
const windowIdentity = "window-identity-a";
const actionId = "legacy-unattributed-action";
const legacyKey = `tuvis.opencodeNative.action.${sessionId}`;
const windowKey = `${legacyKey}.window.${encodeURIComponent(windowIdentity)}`;

beforeEach(() => {
  sessionStorage.clear();
  MockEventSource.reset();
  sessionStorage.setItem(legacyKey, actionId);
  vi.stubGlobal("EventSource", MockEventSource);
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (init?.method === "POST" && url.endsWith(`/${actionId}/verify`)) {
        return Response.json({ actionId, state: "unconfirmed" });
      }
      if (init?.method && init.method !== "GET") {
        throw new Error(`Unexpected write: ${init.method} ${url}`);
      }
      if (url.includes("/opencode/view")) {
        return Response.json({
          sessionId,
          bindingToken: "window-binding",
          revision: 1,
          complete: true,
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
      if (url.includes("/opencode/agents")) {
        return Response.json({ current: "build", options: [{ id: "build", name: "Build" }] });
      }
      if (url.includes("/opencode/outbox")) {
        return Response.json({ sessionId, revision: 0, paused: false, items: [] });
      }
      if (url.includes("/opencode/actions?")) return Response.json([]);
      if (url.includes("/opencode/actions/")) {
        return Response.json({ actionId, state: "unconfirmed" });
      }
      throw new Error(`Unexpected request: ${url}`);
    })
  );
});

afterEach(() => {
  cleanup();
  sessionStorage.clear();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

it("旧版 SID 发送锚保留为来源未明的独立核对入口，不锁定或归属当前窗口", async () => {
  render(<OpenCodeNativePanel sessionId={sessionId} windowIdentity={windowIdentity} />);
  await screen.findByTestId("native-messages-toggle");
  fireEvent.change(screen.getByTestId("native-input"), { target: { value: "当前窗口新消息" } });
  expect(screen.getByTestId("native-send")).toBeEnabled();
  expect(screen.queryByTestId("native-recovery")).toBeNull();

  const row = await screen.findByTestId("native-action-anchor");
  expect(row).toHaveAttribute("data-action-id", actionId);
  expect(sessionStorage.getItem(legacyKey)).toBe(actionId);
  expect(sessionStorage.getItem(windowKey)).toBeNull();
  expect(vi.mocked(fetch).mock.calls.filter(([, init]) => init?.method === "POST")).toHaveLength(0);

  fireEvent.click(within(row).getByTestId("native-action-verify"));
  await waitFor(() => {
    const posts = vi.mocked(fetch).mock.calls.filter(([, init]) => init?.method === "POST");
    expect(posts).toHaveLength(1);
    expect(String(posts[0][0])).toContain(`/${actionId}/verify`);
  });
  expect(sessionStorage.getItem(legacyKey)).toBe(actionId);
  expect(sessionStorage.getItem(windowKey)).toBeNull();
  expect(screen.getByTestId("native-send")).toBeEnabled();
});
