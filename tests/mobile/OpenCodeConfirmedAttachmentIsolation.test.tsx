import { rememberConfirmedHostId, resetConfirmedHostIdForTests } from "@/mobile/api";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import OpenCodeNativePanel from "@/mobile/OpenCodeNativePanel";
import { resetActionAnchorMemoryForTests } from "@/mobile/opencodeActionAnchors";
import { MockEventSource } from "./eventSourceMock";
import { expectReceipt } from "./receiptState";

const session = "confirmed-attachment-isolation";
const response = (body: unknown) => Response.json(body);
let actionId: string;
let confirmUrls: string[];
let releaseConfirm: (value: Response) => void;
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
    this.responseText = JSON.stringify({ objectId: `object-${path}`, path, size: 1 });
    this.onload?.();
  }
}

beforeEach(() => {
  rememberConfirmedHostId("fixture-host");
  sessionStorage.clear();
  resetActionAnchorMemoryForTests();
  MockEventSource.reset();
  FakeXHR.requests = [];
  actionId = "";
  confirmUrls = [];
  confirmation = new Promise((resolve) => {
    releaseConfirm = resolve;
  });
  vi.spyOn(window, "confirm").mockReturnValue(true);
  vi.stubGlobal("EventSource", MockEventSource);
  vi.stubGlobal("XMLHttpRequest", FakeXHR);
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (init?.method === "POST" && url.endsWith("/confirm-unknown")) {
        confirmUrls.push(url);
        return confirmation;
      }
      if (
        init?.method === "POST" &&
        new URL(url, "http://localhost").pathname.endsWith("/opencode/actions")
      ) {
        actionId = JSON.parse(String(init.body)).actionId;
        return response({ actionId, state: "unconfirmed" });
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
      }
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
  vi.restoreAllMocks();
  sessionStorage.clear();
  resetActionAnchorMemoryForTests();
  vi.unstubAllGlobals();
});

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

async function sendAndConfirm() {
  fireEvent.change(await screen.findByTestId("native-input"), { target: { value: "发送草稿" } });
  fireEvent.click(screen.getByTestId("native-send"));
  await screen.findByTestId("native-receipt-unconfirmed");
  fireEvent.click(screen.getByTestId("native-confirm-unknown"));
  await waitFor(() => expect(confirmUrls).toHaveLength(1));
  expect(confirmUrls[0]).toContain(`/${actionId}/confirm-unknown`);
}

it("发送锚持久化后删除失败，确认回执仍收敛并消费原附件", async () => {
  render(<OpenCodeNativePanel sessionId={session} />);
  await screen.findByTestId("native-input");
  await addFile("original.txt");
  await sendAndConfirm();
  expect(sessionStorage.getItem(`tuvis.opencodeNative.action.${session}`)).toBe(actionId);
  const removeItem = vi.spyOn(Storage.prototype, "removeItem").mockImplementation(() => {
    throw new Error("storage unavailable");
  });
  await act(async () => releaseConfirm(response({ actionId, state: "confirmed" })));
  expect(removeItem).toHaveBeenCalled();
  expect(await expectReceipt("confirmed")).toBeVisible();
  expect(screen.queryByText("original.txt")).toBeNull();
});

it("确认在途切换绑定时消费 A 的附件并保留 B 的编辑", async () => {
  const view = render(<OpenCodeNativePanel sessionId={session} windowIdentity="a" />);
  await screen.findByTestId("native-input");
  await addFile("a-original.txt");
  await sendAndConfirm();
  view.rerender(<OpenCodeNativePanel sessionId={session} windowIdentity="b" />);
  const input = await screen.findByTestId("native-input");
  fireEvent.change(input, { target: { value: "B 的编辑" } });
  await addFile("b-later.txt");
  await act(async () => releaseConfirm(response({ actionId, state: "confirmed" })));
  expect(screen.getByTestId("native-input")).toHaveValue("B 的编辑");
  expect(screen.getByText("b-later.txt")).toBeVisible();
  view.rerender(<OpenCodeNativePanel sessionId={session} windowIdentity="a" />);
  await waitFor(() => expect(screen.queryByText("a-original.txt")).toBeNull());
});
