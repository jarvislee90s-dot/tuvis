import { act, cleanup, fireEvent, render, waitFor, within } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import OpenCodeNativeQueue, { resetQueueControlMemoryForTests } from "@/mobile/OpenCodeNativeQueue";

const sid = "two-windows";
const key = (id: string) => `tuvis.opencodeNative.outboxControl.${sid}.window.${id}`;

afterEach(() => {
  cleanup();
  resetQueueControlMemoryForTests();
  sessionStorage.clear();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

it("同会话窗口各自读取队列并隔离控制锚，所有控制动作携带窗口身份", async () => {
  sessionStorage.clear();
  const reads: string[] = [];
  const posts: Array<{ actionId: string; windowIdentity: string | null }> = [];
  const releases: Array<(response: Response) => void> = [];
  const paused: Record<string, boolean> = { a: false, b: false };
  vi.spyOn(window, "confirm").mockReturnValue(true);
  vi.stubGlobal(
    "fetch",
    vi.fn((input: RequestInfo | URL, init?: RequestInit) => {
      const url = new URL(String(input), "http://localhost");
      if (init?.method === "POST") {
        posts.push({
          ...JSON.parse(String(init.body)),
          windowIdentity: url.searchParams.get("windowIdentity"),
        });
        return new Promise<Response>((resolve) => releases.push(resolve));
      }
      if (url.pathname.endsWith("/opencode/outbox")) {
        const id = url.searchParams.get("windowIdentity")!;
        reads.push(id);
        return Promise.resolve(
          Response.json({
            sessionId: sid,
            revision: 1,
            paused: paused[id],
            items: [
              {
                actionId: `item-${id}`,
                owner: "tuvis",
                state: "queued",
                reasonCode: "OC_BINDING_STALE",
                textSummary: `window-${id}`,
                attachmentCount: 0,
              },
            ],
          })
        );
      }
      return Promise.resolve(
        Response.json({ actionId: url.pathname.split("/").pop(), state: "unconfirmed" })
      );
    })
  );
  const decisions = {
    pause_outbox: { compatibility: "supported" as const, allowed: true, reasonCode: null },
    resume_outbox: { compatibility: "supported" as const, allowed: true, reasonCode: null },
    retract_outbox: { compatibility: "supported" as const, allowed: true, reasonCode: null },
    rebind_outbox: { compatibility: "supported" as const, allowed: true, reasonCode: null },
  };
  const a = render(
    <OpenCodeNativeQueue
      sessionId={sid}
      bindingToken="binding"
      windowIdentity="a"
      operationDecisions={decisions}
    />
  );
  const b = render(
    <OpenCodeNativeQueue
      sessionId={sid}
      bindingToken="binding"
      windowIdentity="b"
      operationDecisions={decisions}
    />
  );
  await within(a.container).findByTestId("outbox-local-item-a");
  await within(b.container).findByTestId("outbox-local-item-b");
  expect(reads).toEqual(expect.arrayContaining(["a", "b"]));
  expect(within(a.container).queryByTestId("outbox-local-item-b")).toBeNull();
  expect(within(b.container).queryByTestId("outbox-local-item-a")).toBeNull();
  fireEvent.click(within(a.container).getByTestId("outbox-pause"));
  await waitFor(() => expect(sessionStorage.getItem(key("a"))).toBeTruthy());
  expect(sessionStorage.getItem(key("b"))).toBeNull();
  expect(within(b.container).getByTestId("outbox-retract-item-b")).toBeEnabled();
  fireEvent.click(within(b.container).getByTestId("outbox-retract-item-b"));
  await waitFor(() => expect(posts).toHaveLength(2));
  expect(sessionStorage.getItem(key("a"))).toBe(posts[0].actionId);
  expect(sessionStorage.getItem(key("b"))).toBe(posts[1].actionId);
  expect(posts[0]).toMatchObject({
    windowIdentity: "a",
    operation: { kind: "set_outbox_paused", paused: true },
  });
  expect(posts[1]).toMatchObject({
    windowIdentity: "b",
    operation: { kind: "retract_outbox", targetActionId: "item-b" },
  });
  paused.a = true;
  await act(async () =>
    releases[0](Response.json({ actionId: posts[0].actionId, state: "settled" }))
  );
  await waitFor(() => expect(sessionStorage.getItem(key("a"))).toBeNull());
  expect(sessionStorage.getItem(key("b"))).toBe(posts[1].actionId);
  await act(async () =>
    releases[1](Response.json({ actionId: posts[1].actionId, state: "settled" }))
  );
  await waitFor(() => expect(sessionStorage.getItem(key("b"))).toBeNull());
  expect(within(a.container).queryByTestId("outbox-prioritize-item-a")).toBeNull();
  expect(within(a.container).getByTestId("outbox-retract-item-a")).toBeEnabled();
  for (const [testId, kind] of [
    ["outbox-pause", "set_outbox_paused"],
    ["outbox-rebind-item-a", "rebind_outbox"],
  ]) {
    const button = within(a.container).getByTestId(testId);
    await waitFor(() => expect(button).toBeEnabled());
    fireEvent.click(button);
    const index = posts.length - 1;
    await waitFor(() => expect(posts[index].operation.kind).toBe(kind));
    expect(posts[index].windowIdentity).toBe("a");
    if (kind === "set_outbox_paused") {
      expect(posts[index].operation.paused).toBe(false);
      paused.a = false;
    } else expect(posts[index].operation.targetActionId).toBe("item-a");
    await act(async () =>
      releases[index](Response.json({ actionId: posts[index].actionId, state: "settled" }))
    );
    await waitFor(() => expect(sessionStorage.getItem(key("a"))).toBeNull());
  }
});
