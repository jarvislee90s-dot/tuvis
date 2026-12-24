import { rememberConfirmedHostId, resetConfirmedHostIdForTests } from "@/mobile/api";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import OpenCodeNativePanel from "@/mobile/OpenCodeNativePanel";
import { resetActionAnchorMemoryForTests } from "@/mobile/opencodeActionAnchors";
import { MockEventSource } from "./eventSourceMock";
import { expectReceipt } from "./receiptState";

let session = "isolated-unclaimed-send";
let key = `tuvis.opencodeNative.action.${session}`;
let sessionSequence = 0;
const response = (body: unknown) => Response.json(body);
let actionId: string;
let verifyReason: string | undefined;
let verifyUrls: string[];
let confirmResolve: (value: Response) => void;
let confirmation: Promise<Response>;

class FakeXHR {
  static requests: FakeXHR[] = [];
  upload = { onprogress: null };
  onload: (() => void) | null = null;
  onabort: (() => void) | null = null;
  status = 0;
  responseText = "";
  open() {}
  setRequestHeader() {}
  send() {
    FakeXHR.requests.push(this);
  }
  abort() {
    this.onabort?.();
  }
  succeed(path: string) {
    this.status = 200;
    this.responseText = JSON.stringify({ path, size: 1 });
    this.onload?.();
  }
}

beforeEach(() => {
  rememberConfirmedHostId("fixture-host");
  session = `isolated-unclaimed-send-${++sessionSequence}`;
  key = `tuvis.opencodeNative.action.${session}`;
  sessionStorage.clear();
  resetActionAnchorMemoryForTests();
  MockEventSource.reset();
  FakeXHR.requests = [];
  actionId = "";
  verifyReason = undefined;
  verifyUrls = [];
  confirmation = new Promise((resolve) => {
    confirmResolve = resolve;
  });
  vi.spyOn(window, "confirm").mockReturnValue(true);
  vi.stubGlobal("EventSource", MockEventSource);
  vi.stubGlobal("XMLHttpRequest", FakeXHR);
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (init?.method === "POST" && url.endsWith("/verify")) {
        verifyUrls.push(url);
        return response({
          actionId,
          state: "not_sent",
          ...(verifyReason ? { reasonCode: verifyReason } : {}),
        });
      }
      if (init?.method === "POST" && url.endsWith("/confirm-unknown")) return confirmation;
      if (init?.method === "POST" && url.endsWith("/opencode/actions")) {
        actionId = JSON.parse(String(init.body)).actionId;
        return response({ actionId, state: "unconfirmed" });
      }
      if (url.includes("/opencode/view"))
        return response({
          sessionId: session,
          bindingToken: "isolated-binding",
          revision: 1,
          complete: true,
          readCapabilities: { confirmUnknown: true },
          capabilities: { send: { allowed: true, evidence: "prompt", reasonCode: null } },
          operationDecisions: {
            send: { compatibility: "supported", allowed: true, reasonCode: null },
            attachments: { compatibility: "supported", allowed: true, reasonCode: null },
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
        return response({ current: "build", options: [{ id: "build", name: "Build" }] });
      if (url.includes("/opencode/outbox"))
        return response({ sessionId: session, revision: 0, paused: false, items: [] });
      if (url.includes("/opencode/actions?")) return response([]);
      if (url.includes("/opencode/actions/")) return response({ actionId, state: "unconfirmed" });
      throw new Error(`Unexpected request: ${url}`);
    })
  );
});

afterEach(() => {
  cleanup();
  resetConfirmedHostIdForTests();
  sessionStorage.clear();
  resetActionAnchorMemoryForTests();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

async function send() {
  fireEvent.change(await screen.findByTestId("native-input"), { target: { value: "原发送草稿" } });
  fireEvent.click(screen.getByTestId("native-send"));
  await screen.findByTestId("native-receipt-unconfirmed");
  expect(sessionStorage.getItem(key)).toBe(actionId);
}

async function addFile(name: string) {
  await waitFor(() => expect(screen.getByTestId("native-file-input")).toBeEnabled());
  const index = FakeXHR.requests.length;
  fireEvent.change(screen.getByTestId("native-file-input"), {
    target: { files: [new File(["x"], name)] },
  });
  await waitFor(() => expect(FakeXHR.requests).toHaveLength(index + 1));
  act(() => FakeXHR.requests[index].succeed(`/project/${name}`));
  await waitFor(() =>
    expect(screen.getByText(name).closest('[data-testid="native-attachment"]')).toHaveAttribute(
      "data-status",
      "ready"
    )
  );
}

it("无理由 not_sent 核对保持原发送未决与防重锁", async () => {
  render(<OpenCodeNativePanel sessionId={session} />);
  await send();
  fireEvent.click(screen.getByTestId("native-verify"));
  await waitFor(() => expect(verifyUrls).toHaveLength(1));
  expect(verifyUrls[0]).toContain(`/${actionId}/verify`);
  await waitFor(() => expect(sessionStorage.getItem(key)).toBe(actionId));
  expect(screen.getByTestId("native-verify")).toBeEnabled();
  expect(screen.getByTestId("native-send")).toBeDisabled();
  expect(screen.queryByTestId("native-receipt-not-sent")).toBeNull();
  expect(screen.getByTestId("native-receipt-unconfirmed")).toBeVisible();
});

it("有明确理由的 not_sent 核对收敛并允许重发", async () => {
  verifyReason = "binding_unverified";
  render(<OpenCodeNativePanel sessionId={session} />);
  await send();
  fireEvent.click(screen.getByTestId("native-verify"));
  await screen.findByTestId("native-receipt-not-sent");
  expect(verifyUrls[0]).toContain(`/${actionId}/verify`);
  expect(sessionStorage.getItem(key)).toBeNull();
  expect(screen.getByTestId("native-send")).toBeEnabled();
});

it("确认未知返回 confirmed 只消费冻结附件并保留后续编辑", async () => {
  render(<OpenCodeNativePanel sessionId={session} />);
  await screen.findByTestId("native-input");
  await addFile("original.txt");
  await send();
  fireEvent.change(screen.getByTestId("native-input"), { target: { value: "后续编辑" } });
  await addFile("later.txt");
  fireEvent.click(screen.getByTestId("native-confirm-unknown"));
  await act(async () => confirmResolve(response({ actionId, state: "confirmed" })));
  await expectReceipt("confirmed");
  expect(screen.getByTestId("native-input")).toHaveValue("后续编辑");
  expect(screen.queryByText("original.txt")).toBeNull();
  expect(screen.getByText("later.txt")).toBeVisible();
  expect(sessionStorage.getItem(key)).toBeNull();
});
