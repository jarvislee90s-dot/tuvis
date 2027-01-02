import { cleanup, fireEvent, render, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import OpenCodeNativePanel from "@/mobile/OpenCodeNativePanel";
import { readActionAnchors, resetActionAnchorMemoryForTests } from "@/mobile/opencodeActionAnchors";
import { MockEventSource } from "./eventSourceMock";

const sessionId = "acknowledged-shared-session";
const legacyId = "legacy-unknown-origin";
const legacyKey = `tuvis.opencodeNative.action.${sessionId}`;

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

function installFetch() {
  const reads: string[] = [];
  const verifies: string[] = [];
  const sends: string[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = new URL(String(input), "http://localhost");
      if (url.pathname.endsWith("/opencode/actions") && init?.method === "POST") {
        const actionId = JSON.parse(String(init.body)).actionId as string;
        sends.push(actionId);
        return Response.json({ actionId, state: "acknowledged", nativeId: "native-message-a" });
      }
      const action = url.pathname.match(/\/opencode\/actions\/([^/]+)(\/verify)?$/);
      if (action) {
        const id = decodeURIComponent(action[1]);
        if (action[2]) {
          verifies.push(id);
          return Response.json({ actionId: id, state: "unconfirmed" });
        }
        reads.push(id);
        return Response.json({
          actionId: id,
          state: id === legacyId ? "unconfirmed" : "confirmed",
        });
      }
      if (url.pathname.endsWith("/opencode/view")) {
        return Response.json({
          sessionId,
          bindingToken: `binding-${url.searchParams.get("windowIdentity")}`,
          revision: 1,
          complete: true,
          capabilities: { send: { allowed: true, evidence: "prompt", reasonCode: null } },
          operationDecisions: {
            send: { compatibility: "supported", allowed: true, reasonCode: null },
          },
          readCapabilities: { readActionList: false },
          messages: [],
          pending: [],
          inbox: [],
          runtimeState: "ready",
          files: {},
          route: "opencode_native",
          routeReasonCode: null,
        });
      }
      if (url.pathname.endsWith("/opencode/agents"))
        return Response.json({ current: "build", options: [{ id: "build", name: "Build" }] });
      if (url.pathname.endsWith("/opencode/outbox"))
        return Response.json({ sessionId, revision: 0, paused: false, items: [] });
      if (url.pathname.endsWith("/opencode/actions")) return Response.json([]);
      throw new Error(`Unexpected request: ${url}`);
    })
  );
  return { reads, verifies, sends };
}

it("A 已受理发送的恢复行不会被同 SID 的 B 查询、清理或显示", async () => {
  const { reads, sends } = installFetch();
  const clock = vi.spyOn(Date, "now");
  const now = Date.now();
  clock.mockReturnValue(now);
  const a = render(<OpenCodeNativePanel sessionId={sessionId} windowIdentity="a" />);
  fireEvent.change(await within(a.container).findByTestId("native-input"), {
    target: { value: "A 的消息" },
  });
  await waitFor(() => expect(within(a.container).getByTestId("native-send")).toBeEnabled());
  fireEvent.click(within(a.container).getByTestId("native-send"));
  await waitFor(() => expect(sends).toHaveLength(1));
  const actionId = sends[0];
  await waitFor(() =>
    expect(readActionAnchors(sessionId).some((row) => row.actionId === actionId)).toBe(true)
  );
  a.unmount();

  // 超过自动重读阈值；若 B 错读该锚，替身返回 confirmed，错误清理会可见。
  clock.mockReturnValue(now + 30_000);
  reads.length = 0;
  const b = render(<OpenCodeNativePanel sessionId={sessionId} windowIdentity="b" />);
  await within(b.container).findByTestId("native-input");
  await waitFor(() =>
    expect(
      vi.mocked(fetch).mock.calls.some(([input]) => String(input).includes("/opencode/view"))
    ).toBe(true)
  );
  expect(reads).not.toContain(actionId);
  expect(readActionAnchors(sessionId).some((row) => row.actionId === actionId)).toBe(true);
  expect(
    within(b.container)
      .queryAllByTestId("native-action-anchor")
      .map((row) => row.dataset.actionId)
  ).not.toContain(actionId);
  expect(sends).toEqual([actionId]);
});

it("动作列表不可读且代际死亡状态未知时，原窗口仍可核对已受理发送，另一窗口不可见", async () => {
  const { verifies, sends } = installFetch();
  const a = render(<OpenCodeNativePanel sessionId={sessionId} windowIdentity="a" />);
  fireEvent.change(await within(a.container).findByTestId("native-input"), {
    target: { value: "A 的消息" },
  });
  await waitFor(() => expect(within(a.container).getByTestId("native-send")).toBeEnabled());
  fireEvent.click(within(a.container).getByTestId("native-send"));
  await waitFor(() => expect(sends).toHaveLength(1));
  const actionId = sends[0];
  await waitFor(() =>
    expect(readActionAnchors(sessionId).some((row) => row.actionId === actionId)).toBe(true)
  );
  a.unmount();

  const b = render(<OpenCodeNativePanel sessionId={sessionId} windowIdentity="b" />);
  await within(b.container).findByTestId("native-input");
  expect(within(b.container).queryByTestId("native-action-anchor")).toBeNull();

  const restored = render(<OpenCodeNativePanel sessionId={sessionId} windowIdentity="a" />);
  const row = await within(restored.container).findByTestId("native-action-anchor");
  expect(row).toHaveAttribute("data-action-id", actionId);
  fireEvent.click(within(row).getByTestId("native-action-verify"));
  await waitFor(() => expect(verifies).toEqual([actionId]));
  expect(sends).toEqual([actionId]);
  expect(within(b.container).queryByTestId("native-action-anchor")).toBeNull();
});

it("旧版来源未知的发送锚仍可由窗口 B 独立核对", async () => {
  sessionStorage.setItem(legacyKey, legacyId);
  const { verifies } = installFetch();
  const b = render(<OpenCodeNativePanel sessionId={sessionId} windowIdentity="b" />);
  const row = await within(b.container).findByTestId("native-action-anchor");
  expect(row).toHaveAttribute("data-action-id", legacyId);
  fireEvent.change(within(b.container).getByTestId("native-input"), {
    target: { value: "B 的新消息" },
  });
  expect(within(b.container).getByTestId("native-send")).toBeEnabled();
  fireEvent.click(within(row).getByTestId("native-action-verify"));
  await waitFor(() => expect(verifies).toEqual([legacyId]));
  expect(sessionStorage.getItem(legacyKey)).toBe(legacyId);
});
