import { rememberConfirmedHostId, resetConfirmedHostIdForTests } from "@/mobile/api";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import OpenCodeNativePanel from "@/mobile/OpenCodeNativePanel";
import { resetActionAnchorMemoryForTests } from "@/mobile/opencodeActionAnchors";

const target = vi.hoisted(() => ({ binding: "binding-a", version: 1 }));
vi.mock("@/mobile/useOpenCodeNative", () => ({
  default: () => ({
    view: {
      sessionId: "stale-send",
      bindingToken: target.binding,
      routeVersion: target.version,
      revision: 1,
      complete: true,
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
    },
    error: null,
    readFailed: false,
    refresh: () => {},
    reselect: () => {},
  }),
}));

class Upload {
  static requests: Upload[] = [];
  upload = { onprogress: null };
  onload: (() => void) | null = null;
  onabort: (() => void) | null = null;
  status = 0;
  responseText = "";
  open() {}
  setRequestHeader() {}
  send() {
    Upload.requests.push(this);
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

let release: (response: Response) => void;
let posts: Array<{ actionId: string; operation: { text: string; attachmentPaths: string[] } }>;

beforeEach(() => {
  rememberConfirmedHostId("fixture-host");
  target.binding = "binding-a";
  target.version = 1;
  Upload.requests = [];
  posts = [];
  sessionStorage.clear();
  resetActionAnchorMemoryForTests();
  const pending = new Promise<Response>((resolve) => {
    release = resolve;
  });
  vi.stubGlobal("XMLHttpRequest", Upload);
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (
        new URL(url, "http://localhost").pathname.endsWith("/opencode/actions") &&
        init?.method === "POST"
      ) {
        posts.push(JSON.parse(String(init.body)));
        return pending;
      }
      if (url.includes("/opencode/agents")) return Response.json({ current: null, options: [] });
      if (url.includes("/opencode/outbox"))
        return Response.json({ sessionId: "stale-send", revision: 0, paused: false, items: [] });
      if (url.includes("/opencode/actions/")) return Response.json({ state: "unconfirmed" });
      throw new Error(`Unexpected request: ${url}`);
    })
  );
});

afterEach(() => {
  cleanup();
  resetConfirmedHostIdForTests();
  vi.unstubAllGlobals();
  sessionStorage.clear();
  resetActionAnchorMemoryForTests();
});

async function addFile(name: string) {
  await waitFor(() => expect(screen.getByTestId("native-file-input")).toBeEnabled());
  const index = Upload.requests.length;
  fireEvent.change(screen.getByTestId("native-file-input"), {
    target: { files: [new File(["x"], name)] },
  });
  await waitFor(() => expect(Upload.requests).toHaveLength(index + 1));
  act(() => Upload.requests[index].succeed(`/project/${name}`));
  await waitFor(() =>
    expect(screen.getByText(name).closest('[data-testid="native-attachment"]')).toHaveAttribute(
      "data-status",
      "ready"
    )
  );
}

it.each([
  ["绑定", "confirmed"],
  ["绑定", "queued"],
  ["路由版本", "confirmed"],
  ["路由版本", "queued"],
] as const)("%s 变化后旧动作返回 %s，未编辑原稿不能处于可重复发送状态", async (change, state) => {
  const panel = render(<OpenCodeNativePanel sessionId="stale-send" windowIdentity="same-window" />);
  fireEvent.change(await screen.findByTestId("native-input"), { target: { value: "原稿" } });
  await waitFor(() => expect(screen.getByTestId("native-send")).toBeEnabled());
  fireEvent.click(screen.getByTestId("native-send"));
  await waitFor(() => expect(posts).toHaveLength(1));
  if (change === "绑定") target.binding = "binding-b";
  else target.version = 2;
  panel.rerender(<OpenCodeNativePanel sessionId="stale-send" windowIdentity="same-window" />);
  await act(async () => release(Response.json({ actionId: posts[0].actionId, state })));
  const originalCanBeResent =
    (screen.getByTestId("native-input") as HTMLTextAreaElement).value === "原稿" &&
    !(screen.getByTestId("native-send") as HTMLButtonElement).disabled;
  expect(originalCanBeResent).toBe(false);
  expect(posts).toHaveLength(1);
});

it.each([
  ["绑定", "confirmed"],
  ["绑定", "queued"],
  ["路由版本", "confirmed"],
  ["路由版本", "queued"],
] as const)("%s 变化后旧动作返回 %s，保留后续编辑和新附件", async (change, state) => {
  const panel = render(<OpenCodeNativePanel sessionId="stale-send" windowIdentity="same-window" />);
  fireEvent.change(await screen.findByTestId("native-input"), { target: { value: "原稿" } });
  await waitFor(() => expect(screen.getByTestId("native-send")).toBeEnabled());
  fireEvent.click(screen.getByTestId("native-send"));
  await waitFor(() => expect(posts).toHaveLength(1));
  if (change === "绑定") target.binding = "binding-b";
  else target.version = 2;
  panel.rerender(<OpenCodeNativePanel sessionId="stale-send" windowIdentity="same-window" />);
  fireEvent.change(screen.getByTestId("native-input"), { target: { value: "后续编辑" } });
  await addFile("new.txt");
  await act(async () => release(Response.json({ actionId: posts[0].actionId, state })));
  expect(screen.getByTestId("native-input")).toHaveValue("后续编辑");
  expect(screen.getByText("new.txt")).toBeVisible();
  expect(posts).toHaveLength(1);
});
