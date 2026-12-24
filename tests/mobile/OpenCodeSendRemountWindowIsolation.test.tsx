import { cleanup, fireEvent, render, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import OpenCodeNativePanel from "@/mobile/OpenCodeNativePanel";
import { resetActionAnchorMemoryForTests } from "@/mobile/opencodeActionAnchors";
import { MockEventSource } from "./eventSourceMock";
import { expectReceipt, panelReceiptKind } from "./receiptState";

const session = "remount-shared-session";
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

it("存储不可写且无权威动作列表时阻止发送并提示原因", async () => {
  const session = "storage-failure-no-authoritative-list";
  const posts: string[] = [];
  const storageWrite = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
    throw new DOMException("Storage unavailable", "QuotaExceededError");
  });
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (init?.method === "POST") {
        posts.push(url);
        return Response.json({ state: "unconfirmed" });
      }
      if (url.includes("/opencode/view"))
        return Response.json({
          sessionId: session,
          bindingToken: "binding-a",
          revision: 1,
          complete: true,
          capabilities: { send: { allowed: true, evidence: "prompt", reasonCode: null } },
          operationDecisions: {
            send: { compatibility: "supported", allowed: true, reasonCode: null },
          },
          readCapabilities: { readActionList: false, readOutbox: true },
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
      throw new Error(`Unexpected request: ${url}`);
    })
  );

  const panel = render(<OpenCodeNativePanel sessionId={session} windowIdentity="a" />);
  fireEvent.change(await within(panel.container).findByTestId("native-input"), {
    target: { value: "需要安全发送" },
  });
  const send = within(panel.container).getByTestId("native-send");
  await waitFor(() => expect(send).toBeEnabled());
  fireEvent.click(send);

  await waitFor(() => {
    expect(storageWrite).toHaveBeenCalled();
    expect(posts).toEqual([]);
    expect(within(panel.container).getByTestId("native-receipt-rejected")).toHaveTextContent(
      /(?:无法|不能|失败).*(?:存储|保存|恢复)|(?:存储|保存|恢复).*(?:无法|不能|失败)|(?:cannot|unable|failed|unavailable).*(?:stor|sav|recover)|(?:stor|sav|recover).*(?:cannot|unable|failed|unavailable)/i
    );
  });
});

it("发送锚持久化后写入失败，重挂同窗口仍核对并锁定，其他窗口可发送", async () => {
  const session = "storage-failure-remount-session";
  const posts: string[] = [];
  const reads: string[] = [];
  let storageWrite: ReturnType<typeof vi.spyOn> | undefined;
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (
        new URL(url, "http://localhost").pathname.endsWith("/opencode/actions") &&
        init?.method === "POST"
      ) {
        const id = JSON.parse(String(init.body)).actionId;
        posts.push(id);
        if (posts.length === 1) {
          expect(sessionStorage.getItem(`tuvis.opencodeNative.action.${session}.window.a`)).toBe(
            id
          );
          storageWrite = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
            throw new DOMException("Storage unavailable", "QuotaExceededError");
          });
        }
        return Response.json({ actionId: id, state: "unconfirmed" });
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
      const verify = new URL(url, "http://localhost").pathname.match(
        /\/opencode\/actions\/([^/]+)\/verify$/
      );
      if (verify && init?.method === "POST") {
        const id = decodeURIComponent(verify[1]);
        reads.push(id);
        return Response.json({ actionId: id, state: "unconfirmed" });
      }
      throw new Error(`Unexpected request: ${url}`);
    })
  );

  const a = render(<OpenCodeNativePanel sessionId={session} windowIdentity="a" />);
  fireEvent.change(await within(a.container).findByTestId("native-input"), {
    target: { value: "A 的消息" },
  });
  fireEvent.click(within(a.container).getByTestId("native-send"));
  await within(a.container).findByTestId("native-receipt-unconfirmed");
  expect(posts).toHaveLength(1);
  const originalId = posts[0];
  expect(sessionStorage.getItem(`tuvis.opencodeNative.action.${session}.window.a`)).toBe(
    originalId
  );
  expect(storageWrite).toHaveBeenCalled();
  a.unmount();
  const storageRead = vi.spyOn(Storage.prototype, "getItem").mockImplementation(() => {
    throw new DOMException("Storage unavailable", "SecurityError");
  });

  reads.length = 0;
  const remounted = render(<OpenCodeNativePanel sessionId={session} windowIdentity="a" />);
  await waitFor(() => expect(reads).toContain(originalId));
  await within(remounted.container).findByTestId("native-receipt-unconfirmed");
  fireEvent.change(await within(remounted.container).findByTestId("native-input"), {
    target: { value: "不能重复发送" },
  });
  expect(within(remounted.container).getByTestId("native-send")).toBeDisabled();
  expect(storageRead).toHaveBeenCalled();
  storageRead.mockRestore();
  storageWrite?.mockRestore();

  const b = render(<OpenCodeNativePanel sessionId={session} windowIdentity="b" />);
  fireEvent.change(await within(b.container).findByTestId("native-input"), {
    target: { value: "B 的消息" },
  });
  expect(within(b.container).getByTestId("native-send")).toBeEnabled();
  expect(within(b.container).queryByTestId("native-receipt-unconfirmed")).toBeNull();
  fireEvent.click(within(b.container).getByTestId("native-send"));
  await waitFor(() => expect(posts).toHaveLength(2));
  expect(posts[1]).not.toBe(originalId);
  expect(posts.filter((id) => id === originalId)).toHaveLength(1);
});

it("重挂窗口 A 时只读核对后台已确认的原发送且不影响同会话窗口 B", async () => {
  const posts: string[] = [];
  const reads: string[] = [];
  let confirmed = false;
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (
        new URL(url, "http://localhost").pathname.endsWith("/opencode/actions") &&
        init?.method === "POST"
      ) {
        posts.push(JSON.parse(String(init.body)).actionId);
        return new Promise<Response>(() => {});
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
      const verify = new URL(url, "http://localhost").pathname.match(
        /\/opencode\/actions\/([^/]+)\/verify$/
      );
      if (verify && init?.method === "POST") {
        const id = decodeURIComponent(verify[1]);
        reads.push(id);
        return Response.json({ actionId: id, state: confirmed ? "confirmed" : "unconfirmed" });
      }
      throw new Error(`Unexpected request: ${url}`);
    })
  );

  const a = render(<OpenCodeNativePanel sessionId={session} windowIdentity="a" />);
  const aInput = await within(a.container).findByTestId("native-input");
  fireEvent.change(aInput, { target: { value: "A 的消息" } });
  fireEvent.click(within(a.container).getByTestId("native-send"));
  await waitFor(() => expect(posts).toHaveLength(1));
  const originalId = posts[0];
  expect(sessionStorage.getItem(key("a"))).toBe(originalId);
  a.unmount();

  // 后台已确认，但原 POST 始终没有返回，模拟卸载时回执丢失。
  confirmed = true;
  const b = render(<OpenCodeNativePanel sessionId={session} windowIdentity="b" />);
  const bInput = await within(b.container).findByTestId("native-input");
  fireEvent.change(bInput, { target: { value: "B 的草稿" } });
  expect(sessionStorage.getItem(key("b"))).toBeNull();

  reads.length = 0;
  const remounted = render(<OpenCodeNativePanel sessionId={session} windowIdentity="a" />);
  await waitFor(() => expect(reads).toContain(originalId));
  await waitFor(() => expect(sessionStorage.getItem(key("a"))).toBeNull());
  expect(await expectReceipt("confirmed", remounted.container)).toBeVisible();
  expect(bInput).toHaveValue("B 的草稿");
  expect(sessionStorage.getItem(key("b"))).toBeNull();
  expect(panelReceiptKind(b.container)).not.toBe("confirmed");
  expect(posts).toEqual([originalId]);
});
