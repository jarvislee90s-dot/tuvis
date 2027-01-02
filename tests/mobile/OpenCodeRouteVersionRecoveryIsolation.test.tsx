import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import OpenCodeNativePanel from "@/mobile/OpenCodeNativePanel";
import { panelReceiptKind } from "./receiptState";
import {
  addActionAnchor,
  readActionAnchors,
  resetActionAnchorMemoryForTests,
} from "@/mobile/opencodeActionAnchors";

const route = vi.hoisted(() => ({ version: 1 }));
const sessionId = "route-version-recovery-isolation";
const windowIdentity = "window-a";
const key = `tuvis.opencodeNative.action.${sessionId}.window.${windowIdentity}`;

vi.mock("@/mobile/useOpenCodeNative", () => ({
  default: () => ({
    view: {
      sessionId: "route-version-recovery-isolation",
      bindingToken: "same-binding",
      routeVersion: route.version,
      revision: route.version,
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
    },
    error: null,
    readFailed: false,
    refresh: vi.fn(),
    reselect: vi.fn(),
  }),
}));

let posts: string[];
let verifies: Array<{ id: string; resolve: (response: Response) => void }>;

beforeEach(() => {
  route.version = 1;
  posts = [];
  verifies = [];
  sessionStorage.clear();
  resetActionAnchorMemoryForTests();
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (init?.method === "POST" && url.endsWith("/verify")) {
        const id = decodeURIComponent(new URL(url, "http://localhost").pathname.split("/").at(-2)!);
        return new Promise<Response>((resolve) => verifies.push({ id, resolve }));
      }
      if (
        init?.method === "POST" &&
        new URL(url, "http://localhost").pathname.endsWith("/opencode/actions")
      ) {
        const id = JSON.parse(String(init.body)).actionId;
        posts.push(id);
        return Response.json({ actionId: id, state: "unconfirmed" });
      }
      if (url.includes("/opencode/agents")) return Response.json({ current: null, options: [] });
      if (url.includes("/opencode/outbox"))
        return Response.json({ sessionId, revision: 0, paused: false, items: [] });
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

it("重挂自动核对在途时路由版本变化，旧 confirmed 不解锁或显示为当前回执", async () => {
  const panel = render(
    <OpenCodeNativePanel sessionId={sessionId} windowIdentity={windowIdentity} />
  );
  fireEvent.change(await screen.findByTestId("native-input"), { target: { value: "原消息" } });
  await waitFor(() => expect(screen.getByTestId("native-send")).toBeEnabled());
  fireEvent.click(screen.getByTestId("native-send"));
  await screen.findByTestId("native-receipt-unconfirmed");
  const id = posts[0];
  expect(sessionStorage.getItem(key)).toBe(id);
  panel.unmount();

  const remounted = render(
    <OpenCodeNativePanel sessionId={sessionId} windowIdentity={windowIdentity} />
  );
  await waitFor(() => expect(verifies.map((request) => request.id)).toEqual([id]));
  route.version = 2;
  remounted.rerender(<OpenCodeNativePanel sessionId={sessionId} windowIdentity={windowIdentity} />);
  fireEvent.change(screen.getByTestId("native-input"), { target: { value: "新代际草稿" } });
  expect(screen.getByTestId("native-send")).toBeDisabled();
  await act(async () => verifies[0].resolve(Response.json({ actionId: id, state: "confirmed" })));

  expect(sessionStorage.getItem(key)).toBe(id);
  expect(screen.getByTestId("native-input")).toHaveValue("新代际草稿");
  expect(screen.getByTestId("native-send")).toBeDisabled();
  expect(panelReceiptKind()).not.toBe("confirmed");
  expect(posts).toEqual([id]);
});

it("路由版本变化后旧恢复行核对迟到不删除当前恢复行", async () => {
  const id = "old-stop-action";
  expect(
    addActionAnchor(sessionId, { actionId: id, kind: "stop", windowIdentity: "window-b" })
  ).toBe(true);
  const panel = render(<OpenCodeNativePanel sessionId={sessionId} windowIdentity="window-b" />);
  const row = await screen.findByTestId("native-action-anchor");
  expect(row).toHaveAttribute("data-action-id", id);
  fireEvent.click(within(row).getByTestId("native-action-verify"));
  await waitFor(() => expect(verifies.map((request) => request.id)).toEqual([id]));
  route.version = 2;
  panel.rerender(<OpenCodeNativePanel sessionId={sessionId} windowIdentity="window-b" />);
  await act(async () => verifies[0].resolve(Response.json({ actionId: id, state: "settled" })));

  expect(readActionAnchors(sessionId).some((anchor) => anchor.actionId === id)).toBe(true);
  expect(screen.getByTestId("native-action-anchor")).toHaveAttribute("data-action-id", id);
  expect(posts).toEqual([]);
});
