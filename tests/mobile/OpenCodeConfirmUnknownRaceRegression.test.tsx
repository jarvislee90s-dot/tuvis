import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import OpenCodeNativePanel from "@/mobile/OpenCodeNativePanel";
import { MockEventSource } from "./eventSourceMock";
import { expectReceipt } from "./receiptState";

let session = "confirm-race-session";
let sendKey = `tuvis.opencodeNative.action.${session}`;
let sessionSequence = 0;
const response = (body: unknown) => Response.json(body);
let sent: string[];
let confirms: string[];
let releaseConfirm: (response: Response) => void;
let confirmResult: Promise<Response>;

function installServer() {
  vi.stubGlobal("EventSource", MockEventSource);
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (init?.method === "POST" && url.endsWith("/confirm-unknown")) {
        confirms.push(url);
        return confirmResult;
      }
      if (
        init?.method === "POST" &&
        new URL(url, "http://localhost").pathname.endsWith("/opencode/actions")
      ) {
        const body = JSON.parse(String(init.body)) as { actionId: string };
        sent.push(body.actionId);
        return response({ actionId: body.actionId, state: "unconfirmed" });
      }
      if (url.includes("/opencode/view")) {
        const identity = new URL(url, "http://localhost").searchParams.get("windowIdentity");
        return response({
          sessionId: session,
          bindingToken: `binding-${identity ?? "default"}`,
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
      }
      if (url.includes("/opencode/agents"))
        return response({ current: "build", options: [{ id: "build", name: "Build" }] });
      if (url.includes("/opencode/outbox"))
        return response({ sessionId: session, revision: 0, paused: false, items: [] });
      if (url.includes("/opencode/actions?")) return response([]);
      if (url.includes("/opencode/actions/"))
        return response({ actionId: "unknown", state: "unconfirmed" });
      throw new Error(`Unexpected request: ${url}`);
    })
  );
}

beforeEach(() => {
  session = `confirm-race-session-${++sessionSequence}`;
  sendKey = `tuvis.opencodeNative.action.${session}`;
  sessionStorage.clear();
  MockEventSource.reset();
  sent = [];
  confirms = [];
  confirmResult = new Promise((resolve) => {
    releaseConfirm = resolve;
  });
  vi.spyOn(window, "confirm").mockReturnValue(true);
  installServer();
});

afterEach(() => {
  cleanup();
  sessionStorage.clear();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

async function send(text: string) {
  fireEvent.change(await screen.findByTestId("native-input"), { target: { value: text } });
  fireEvent.click(screen.getByTestId("native-send"));
  await screen.findByTestId("native-receipt-unconfirmed");
}

it("旧动作归档回执迟到时保留后来发送的恢复锚", async () => {
  const old = render(<OpenCodeNativePanel sessionId={session} />);
  await send("动作 A");
  const actionA = sent[0];
  fireEvent.click(screen.getByTestId("native-confirm-unknown"));
  await waitFor(() => expect(confirms).toHaveLength(1));
  expect(confirms[0]).toContain(`/${actionA}/confirm-unknown`);
  old.unmount();
  sessionStorage.removeItem(sendKey);
  // 模拟页面刷新：新页面拥有独立的模块内存，旧请求仍可迟到。
  vi.resetModules();
  const { default: ReloadedPanel } = await import("@/mobile/OpenCodeNativePanel");
  render(<ReloadedPanel sessionId={session} />);
  await send("动作 B");
  const actionB = sent[1];
  expect(actionB).not.toBe(actionA);
  expect(sessionStorage.getItem(sendKey)).toBe(actionB);
  await act(async () =>
    releaseConfirm(response({ actionId: actionA, state: "unknown_confirmed" }))
  );
  expect(sessionStorage.getItem(sendKey)).toBe(actionB);
});

it("确认未知时后端返回 confirmed 应按原动作收敛并显示已确认", async () => {
  render(<OpenCodeNativePanel sessionId={session} />);
  await send("已证实的动作");
  const actionId = sent[0];
  fireEvent.click(screen.getByTestId("native-confirm-unknown"));
  await waitFor(() => expect(confirms).toHaveLength(1));
  expect(confirms[0]).toContain(`/${actionId}/confirm-unknown`);
  await act(async () => releaseConfirm(response({ actionId, state: "confirmed" })));
  expect(await expectReceipt("confirmed")).toBeVisible();
  expect(screen.queryByTestId("native-confirm-unknown-error")).toBeNull();
  expect(sessionStorage.getItem(sendKey)).toBeNull();
});

it("同 SID 不同窗口的本地发送锚互不串用", async () => {
  const first = render(<OpenCodeNativePanel sessionId={session} windowIdentity="window-a" />);
  await send("甲窗消息");
  expect(sent).toHaveLength(1);
  first.unmount();
  render(<OpenCodeNativePanel sessionId={session} windowIdentity="window-b" />);
  await screen.findByTestId("native-messages-toggle");
  const input = await screen.findByTestId("native-input");
  fireEvent.change(input, { target: { value: "乙窗消息" } });
  expect(screen.getByTestId("native-send")).toBeEnabled();
  fireEvent.click(screen.getByTestId("native-send"));
  await waitFor(() => expect(sent).toHaveLength(2));
});
