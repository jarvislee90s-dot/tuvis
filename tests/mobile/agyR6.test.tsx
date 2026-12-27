import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import {
  act,
  cleanup,
  fireEvent,
  render,
  renderHook,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { advancePairingEpoch, subscribePairingEpoch } from "@/mobile/pairing-epoch";
import {
  AgyTraceContext,
  createTrace,
  subscribeTrace,
  traceSummary,
} from "@/mobile/antigravity/trace";
import { useAction } from "@/mobile/antigravity/useAction";
import SessionDetail from "@/mobile/SessionDetail";
import type { Session } from "@/types/session";
import type { SessionMessagesPage } from "@/mobile/api";

afterEach(() => {
  vi.useRealTimers();
  cleanup();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

it("agy_r6_t09_03_copy_projection", async () => {
  // HTTP 边界使用 TC-09-01 的干净正文。原始信封和系统路径的过滤由 Rust 用例验证。
  const session = {
    id: "agy:cli:100:17:root",
    agentType: "antigravity",
    form: "cli",
    status: "idle",
    projectPath: "/demo",
    pid: 17,
  } as Session;
  const path = "/demo/read.rs";
  const answer = "See [read.rs](/demo/read.rs)";
  const page = {
    hostId: "host",
    antigravity: {
      sessionId: session.id,
      form: "cli",
      reason: "recorded",
      pending: false,
      capabilities: {
        read: true,
        send: false,
        queue: false,
        stop: false,
        approval: false,
        question: false,
        plan: false,
      },
    },
    messages: [
      { seq: 0, role: "user", kind: "user", content: "hi", ts: 1798263027000, collapsed: false },
      {
        seq: 1,
        role: "assistant",
        kind: "assistant",
        content: answer,
        ts: 1798263028000,
        collapsed: false,
      },
      {
        seq: 2,
        role: "assistant",
        kind: "tool-call",
        content: "read_file",
        toolName: "read_file",
        toolArgs: JSON.stringify({ files: [{ file_path: path }] }),
        collapsed: true,
        ts: 1798263029000,
      },
    ],
    files: [
      { path, origin: "tool_read", hits: 1, lastSeq: 2, lastTs: 1798263029000, modified: false },
    ],
    truncated: false,
  } satisfies SessionMessagesPage & { hostId: string };
  const previewRequests: URL[] = [];
  vi.stubGlobal("fetch", async (input: string) => {
    const url = new URL(input, location.origin);
    if (url.pathname.endsWith("/session-messages/guarded")) return Response.json(page);
    if (url.pathname.endsWith("/channel")) return Response.json({ via: "lan", limited: false });
    if (url.pathname.endsWith("/file")) {
      previewRequests.push(url);
      return Response.json({ content: "preview-text", mime: "text/plain", size: 12 });
    }
    throw new Error(`Unexpected request ${url.pathname}`);
  });
  const writeText = vi.fn(async () => {});
  const previous = Object.getOwnPropertyDescriptor(navigator, "clipboard");
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
  try {
    render(<SessionDetail session={session} expectedHostId="host" onBack={() => {}} />);
    const user = await screen.findByTestId("msg-0");
    expect(within(user).getByText("hi")).toBeVisible();
    const tool = screen.getByTestId("msg-2");
    const fold = tool.querySelector("details")!;
    expect(fold.open).toBe(false);
    fireEvent.click(fold.querySelector("summary")!);
    expect(fold.open).toBe(true);
    expect(tool).toHaveTextContent("read_file");
    expect(document.body.textContent).not.toMatch(/USER_REQUEST|ADDITIONAL_METADATA|hidden\.png/);
    fireEvent.click(within(screen.getByTestId("assistant-message-copy-1")).getByRole("button"));
    await waitFor(() => expect(writeText).toHaveBeenCalledExactlyOnceWith(answer));
    expect(within(screen.getByTestId("msg-1")).getByTestId("doc-link")).toHaveAttribute(
      "data-file-path",
      path
    );
    fireEvent.click(screen.getByTestId("file-panel-button"));
    const entry = await screen.findByTestId("file-row-0-open");
    expect(entry).toHaveTextContent("read.rs");
    fireEvent.click(entry);
    expect(await screen.findByText("preview-text")).toBeVisible();
    expect(previewRequests.map((url) => Object.fromEntries(url.searchParams))).toEqual([
      expect.objectContaining({
        path,
        session_id: session.id,
        expected_host_id: "host",
        agent_type: "antigravity",
      }),
    ]);
  } finally {
    if (previous) Object.defineProperty(navigator, "clipboard", previous);
    else Reflect.deleteProperty(navigator, "clipboard");
  }
});

type AgyTraceSummary = {
  shortId: string;
  lastSuccess: string | null;
  events: {
    traceId: string;
    node: string;
    event: string;
    reason: string | null;
    outcome: string | null;
    seq: number;
  }[];
};

function traceReader(id: string, refreshSignal?: number) {
  const session = {
    id,
    agentType: "antigravity",
    form: "cli",
    status: "idle",
    projectPath: "/private/SENTINEL-path",
    pid: 17,
  } as Session;
  return (
    <SessionDetail
      refreshSignal={refreshSignal}
      session={session}
      expectedHostId="SENTINEL-host"
      onBack={() => {}}
    />
  );
}

function setupTraceReader() {
  advancePairingEpoch();
  let copied = "";
  const previous = Object.getOwnPropertyDescriptor(navigator, "clipboard");
  Object.defineProperty(navigator, "clipboard", {
    configurable: true,
    value: {
      writeText: async (text: string) => {
        copied = text;
      },
    },
  });
  const views: { trace: string | null; finish: (r: Response) => void }[] = [];
  const network = vi.fn(async (input: string, init?: RequestInit) => {
    const url = new URL(input, location.origin);
    if (url.pathname.endsWith("/antigravity/view")) {
      return new Promise<Response>((finish) => {
        views.push({ trace: new Headers(init?.headers).get("X-Tuvis-Trace"), finish });
      });
    }
    if (url.pathname.endsWith("/channel")) return Response.json({ via: "lan", limited: false });
    const sessionId = url.searchParams.get("session_id");
    return Response.json({
      hostId: "SENTINEL-host",
      antigravity: {
        sessionId,
        form: "cli",
        reason: "recorded",
        pending: false,
        capabilities: { read: true },
        ...(sessionId?.includes("with-view")
          ? {
              control: {
                sessionId,
                hostId: "SENTINEL-host",
                form: "cli",
                phase: "unknown",
                reason: "antigravity_read_only",
                allowed: [],
              },
            }
          : {}),
        token: "SENTINEL-secret",
      },
      messages: [{ seq: 1, role: "user", kind: "user", content: "SENTINEL-message", ts: null }],
      truncated: false,
    });
  });
  vi.stubGlobal("fetch", network);
  return {
    views,
    network,
    async copy(): Promise<AgyTraceSummary> {
      const before = network.mock.calls.length;
      const box = screen.getByTestId("agy-trace");
      if (!box.hasAttribute("open")) fireEvent.click(box.querySelector("summary")!);
      copied = "";
      await act(async () => fireEvent.click(within(box).getByRole("button")));
      expect(network.mock.calls.length).toBe(before);
      expect(copied).not.toContain("SENTINEL");
      return JSON.parse(copied);
    },
    restore() {
      if (previous) Object.defineProperty(navigator, "clipboard", previous);
      else Reflect.deleteProperty(navigator, "clipboard");
    },
  };
}

it("agy_r6_t03_01_branch_trace", async () => {
  const test = setupTraceReader();
  try {
    vi.useFakeTimers();
    const reader = render(traceReader("SENTINEL-no-view"));
    await act(async () => {});
    const skip = await test.copy();
    expect(test.views).toHaveLength(0);
    expect(skip.shortId).toMatch(/^[a-f0-9]{8}$/);
    expect(skip.events).toContainEqual(
      expect.objectContaining({ node: "B3.02", event: "skip", reason: "no_declaration" })
    );
    await act(async () => reader.rerender(traceReader("SENTINEL-with-view-A")));
    expect(test.views).toHaveLength(1);
    const first = test.views[0];
    expect(first.trace).toMatch(/^[a-f0-9]{32}$/);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(8001);
    });
    const timeout = await test.copy();
    expect(timeout.shortId).toBe(first.trace!.slice(0, 8));
    // 请求超时后仍成功呈现本地编辑区，保留请求和超时的原始断点。
    expect(timeout.lastSuccess).toBe("B3.05");
    const firstEvents = timeout.events.filter((e) => e.traceId === first.trace);
    expect(firstEvents).toContainEqual(
      expect.objectContaining({ node: "B3.02", event: "end", outcome: "ok" })
    );
    expect(firstEvents).toContainEqual(
      expect.objectContaining({ node: "B3.05", event: "end", reason: "draft_only" })
    );
    expect(firstEvents).toContainEqual(
      expect.objectContaining({ event: "timeout", reason: "request_timeout" })
    );
    expect(firstEvents.some((e) => e.node === "B3.03")).toBe(false);
    await act(async () => reader.rerender(traceReader("SENTINEL-with-view-B")));
    const old = test.views[1];
    expect(old.trace).not.toBe(first.trace);
    await act(async () => reader.rerender(traceReader("SENTINEL-no-view")));
    await act(async () =>
      old.finish(
        Response.json({
          hostId: "SENTINEL-host",
          sessionId: "SENTINEL-with-view-B",
          form: "cli",
          allowed: [],
          phase: "idle",
        })
      )
    );
    const late = await test.copy();
    expect(late.events).toContainEqual(
      expect.objectContaining({
        traceId: old.trace,
        node: "B3.04",
        event: "drop",
        reason: "response_stale",
      })
    );
  } finally {
    test.restore();
  }
});

it("agy_r6_t03_03_redaction", async () => {
  const test = setupTraceReader();
  try {
    const reader = render(traceReader("SENTINEL-no-view"));
    await screen.findByText("SENTINEL-message");
    const old = await test.copy();
    for (let i = 0; i < 201; i++) fireEvent.focus(window);
    await act(async () => {});
    const summary = await test.copy();
    expect(summary.events).toHaveLength(200);
    expect(summary.events[0].seq).toBeGreaterThan(old.events[old.events.length - 1].seq);
    for (const event of summary.events) {
      expect(Object.keys(event).sort()).toEqual(
        [
          "v",
          "traceId",
          "spanId",
          "parentSpanId",
          "node",
          "side",
          "event",
          "outcome",
          "reason",
          "next",
          "elapsedMs",
          "seq",
          "attempt",
          "targetRef",
          "actionRef",
          "generationRef",
        ].sort()
      );
    }
    await act(async () => {
      advancePairingEpoch();
    });
    reader.rerender(traceReader("SENTINEL-other"));
    const next = await test.copy();
    expect(next.events.some((e) => e.traceId.startsWith(old.shortId))).toBe(false);
    expect(next.events.length).toBeLessThan(200);
    expect(test.network.mock.calls.every(([, init]) => (init?.method ?? "GET") === "GET")).toBe(
      true
    );
  } finally {
    test.restore();
  }
});

function renderTraceAction(appliedImmediately = false) {
  const epoch = advancePairingEpoch();
  const trace = createTrace();
  const host = "SENTINEL-host";
  const sid = "SENTINEL-session";
  let id = "";
  const network = vi.fn(async (_input: string, init?: RequestInit) => {
    if (init?.body) id = JSON.parse(init.body as string).actionId;
    return Response.json({
      hostId: host,
      sessionId: sid,
      actionId: id,
      state: init?.body && !appliedImmediately ? "checking" : "applied",
    });
  });
  vi.stubGlobal("fetch", network);
  const { result } = renderHook(
    () =>
      useAction({
        host,
        sid,
        epoch,
        active: true,
        viewId: "SENTINEL-window",
        queueOnly: false,
        objectIds: [],
        refresh: vi.fn(),
        confirmed: vi.fn(),
        submitted: vi.fn(),
        expire: vi.fn(),
        invalid: vi.fn(),
      }),
    { wrapper: ({ children }) => <AgyTraceContext value={trace}>{children}</AgyTraceContext> }
  );
  return { network, result, trace, getId: () => id };
}

it("agy_r6_trace_action_correlates_without_body_or_identity", async () => {
  const { network, result, trace, getId } = renderTraceAction();
  await act(async () => result.current.submit("SENTINEL-ticket", "SENTINEL-message"));
  await act(async () => result.current.check());
  const id = getId();
  expect(id).toBeTruthy();
  expect(network.mock.calls).toHaveLength(2);
  expect(
    network.mock.calls.map(([, init]) => new Headers(init?.headers).get("X-Tuvis-Trace"))
  ).toEqual([trace.id, trace.id]);
  expect(Object.keys(JSON.parse(network.mock.calls[0][1]!.body as string)).sort()).toEqual(
    ["expectedHostId", "sessionId", "actionId", "binding", "kind", "objectIds", "text"].sort()
  );
  expect(network.mock.calls[1][1]?.method ?? "GET").toBe("GET");
  trace.begin("B3.01").end("failed", "SENTINEL-secret", "SENTINEL-path");
  trace.skip("SENTINEL-node", "SENTINEL-reason");
  const raw = traceSummary(trace);
  expect(raw).not.toContain("SENTINEL");
  expect(raw).not.toContain(id);
  const events = JSON.parse(raw).events as {
    node: string;
    event: string;
    actionRef: string | null;
  }[];
  const action = events.filter((e) => e.actionRef);
  expect(new Set(action.map((e) => e.actionRef)).size).toBe(1);
  expect(action.filter((e) => e.event === "end").map((e) => e.node)).toEqual([
    "C1.01",
    "C1.02",
    "C2.03",
    "D1.03",
  ]);
});

it("agy_r6_trace_fix1_reason_parity", () => {
  advancePairingEpoch();
  const trace = createTrace();
  const codes = (file: string, pattern: RegExp) => {
    const source = readFileSync(resolve(__dirname, "../..", file), "utf8");
    const block = source.match(pattern)![1];
    return [...block.matchAll(/"([a-z_]+)"/g)].map((match) => match[1]).sort();
  };
  const rust = codes(
    "src-tauri/src/services/antigravity_control/trace.rs",
    /const CODES: &\[&str\] = &\[([\s\S]*?)\];/
  );
  const browser = codes(
    "src/mobile/antigravity/trace.ts",
    /const reasons = new Set\(\[([\s\S]*?)\]\);/
  );
  expect.soft(browser).toEqual(rust);
  const union = [...new Set([...rust, ...browser])];
  expect(union).toEqual(
    expect.arrayContaining([
      "contract_unknown",
      "probe_timeout",
      "permit_busy",
      "offline",
      "hidden",
      "request_failed",
      "invalid_response",
    ])
  );
  for (const reason of [...union, "SENTINEL-unregistered"])
    trace.begin("B3.04").end("blocked", reason);
  const summary = JSON.parse(traceSummary(trace)) as AgyTraceSummary;
  expect(summary.events.filter((e) => e.event === "end").map((e) => e.reason)).toEqual([
    ...union,
    null,
  ]);
});

it("agy_r6_trace_fix1_refresh_keeps_request_owner_and_coalesces", async () => {
  const test = setupTraceReader();
  try {
    const responders: (() => void)[] = [];
    const base = test.network.getMockImplementation()!;
    test.network.mockImplementation(async (input, init) => {
      if (input.includes("session-messages/guarded")) {
        await new Promise<void>((done) => responders.push(done));
      }
      return base(input, init);
    });
    const id = "SENTINEL-with-view";
    const reader = render(traceReader(id, 0));
    const initial = await test.copy();
    await act(async () => reader.rerender(traceReader(id, 1)));
    const queued = await test.copy();
    await act(async () => reader.rerender(traceReader(id, 2)));
    const latest = await test.copy();
    expect(new Set([initial.shortId, queued.shortId, latest.shortId]).size).toBe(3);
    expect(responders).toHaveLength(1);
    await act(async () => responders[0]());
    const after = await test.copy();
    const own = (s: AgyTraceSummary, shortId: string) =>
      s.events.filter((e) => e.traceId.startsWith(shortId));
    expect.soft(own(after, latest.shortId).some((e) => e.node === "B1.03")).toBe(false);
    expect
      .soft(own(after, initial.shortId))
      .toContainEqual(expect.objectContaining({ node: "B1.03", event: "end" }));
    expect
      .soft(own(after, queued.shortId))
      .toContainEqual(expect.objectContaining({ node: "B1.02", event: "skip" }));
    expect(responders).toHaveLength(2);
    expect(test.views).toHaveLength(1);
    expect(test.views[0].trace?.slice(0, 8)).toBe(initial.shortId);
    await act(async () => responders[1]());
    await act(async () =>
      test.views[0].finish(
        Response.json({
          hostId: "SENTINEL-host",
          sessionId: id,
          form: "cli",
          phase: "idle",
          allowed: [],
        })
      )
    );
    const final = await test.copy();
    expect(own(final, initial.shortId)).toContainEqual(
      expect.objectContaining({ node: "B3.05", event: "end" })
    );
    expect(own(final, latest.shortId)).toContainEqual(
      expect.objectContaining({ node: "B3.02", event: "skip", reason: "declaration_unchanged" })
    );
    expect(own(final, latest.shortId).some((e) => e.node === "B3.05")).toBe(false);
    expect(test.views).toHaveLength(1);
    await act(async () => reader.rerender(traceReader(id, 3)));
    const fourth = await test.copy();
    expect(own(fourth, fourth.shortId).some((e) => e.node === "B3.05")).toBe(false);
    await act(async () => responders[2]());
    const stable = await test.copy();
    expect(own(stable, stable.shortId)).toContainEqual(
      expect.objectContaining({ node: "B3.02", event: "skip", reason: "declaration_unchanged" })
    );
    expect(test.views).toHaveLength(1);
  } finally {
    test.restore();
  }
});

it.each([3, 6])("agy_r6_trace_fix1_subscriber_throw_%i", async (at) => {
  const { result, network } = renderTraceAction(at === 6);
  let seen = 0;
  const unsubscribe = subscribeTrace(() => {
    if (++seen === at) throw new Error("SENTINEL-observer");
  });
  try {
    await act(async () => result.current.submit("ticket", "text"));
    expect(result.current.loading).toBe(false);
    if (at === 3) await act(async () => result.current.check());
    expect(network.mock.calls.map(([, init]) => init?.method ?? "GET")).toEqual(
      at === 3 ? ["POST", "GET"] : ["POST"]
    );
    expect(result.current.state).toBe("applied");
    expect(result.current.hasPendingSend()).toBe(false);
  } finally {
    unsubscribe();
  }
});

it("agy_r6_trace_fix1_unpair_listener_isolation", () => {
  const trace = createTrace();
  trace.begin("B3.01").end();
  const laterTrace = vi.fn();
  const laterPairing = vi.fn();
  const off = [
    subscribeTrace(() => {
      throw new Error("SENTINEL-observer");
    }),
    subscribeTrace(laterTrace),
    subscribePairingEpoch(laterPairing),
  ];
  try {
    advancePairingEpoch();
    expect(laterTrace).toHaveBeenCalledOnce();
    expect(laterPairing).toHaveBeenCalledOnce();
    trace.begin("B3.01").end();
    expect(JSON.parse(traceSummary(trace)).events).toEqual([]);
  } finally {
    off.forEach((unsubscribe) => unsubscribe());
  }
});

it("agy_r6_trace_fix1_clock_and_projection_fail_closed", () => {
  const trace = createTrace();
  const timer = vi.spyOn(performance, "now").mockImplementation(() => {
    throw new Error("SENTINEL-clock");
  });
  try {
    expect(() => trace.begin("B3.01").end()).not.toThrow();
  } finally {
    timer.mockRestore();
  }
  const bad = {
    toString() {
      throw new Error("SENTINEL-field");
    },
  } as unknown as string;
  expect(() => trace.begin(bad).end("ok", null, bad)).not.toThrow();
  const stringify = vi.spyOn(JSON, "stringify").mockImplementation(() => {
    throw new Error("SENTINEL-copy");
  });
  let copy: string;
  try {
    copy = traceSummary(trace);
  } finally {
    stringify.mockRestore();
  }
  expect(copy).not.toContain("SENTINEL");
});

it("agy_r6_t07_03_explain_readonly", async () => {
  const { fetchSessionMessages } = await import("@/mobile/api");
  const { cliIntent } = await import("@/mobile/antigravity/api");
  const { useControlView } = await import("@/mobile/antigravity/useControlView");
  const { currentPairingEpoch } = await import("@/mobile/pairing-epoch");
  const hostId = "shadow";
  const sessionId = "agy:cli:1:17:root";
  const declaration = { hostId, sessionId, form: "cli", phase: "unknown", allowed: [] } as const;
  const blocked = {
    availability: "unknown",
    reasonCode: "turn_unknown",
    recovery: "recheck",
    generationRef: "g17",
  };
  const ready = {
    availability: "ready",
    reasonCode: "ready",
    recovery: "none",
    generationRef: "g18",
  };
  const draftScope = "a".repeat(64);
  const page = {
    hostId,
    antigravity: {
      sessionId,
      form: "cli",
      reason: "recorded",
      pending: false,
      capabilities: {
        read: true,
        send: false,
        queue: false,
        stop: false,
        approval: false,
        question: false,
        plan: false,
      },
      operationStatus: { send: blocked },
      draftScope,
    },
    messages: [{ seq: 0, role: "user", kind: "user", content: "shadow", ts: 1, collapsed: false }],
    truncated: false,
  };
  const fetch = vi.fn(async () => Response.json(page));
  vi.stubGlobal("fetch", fetch);
  const read = () =>
    fetchSessionMessages("antigravity", sessionId, 100, { expectedHostId: hostId });
  const meta = (await read()).antigravity;
  expect(meta).toMatchObject({ operationStatus: { send: blocked }, draftScope });
  expect(meta?.control).toBeUndefined();
  const noView = renderHook(() => useControlView(meta?.control, currentPairingEpoch(), vi.fn()));
  expect(noView.result.current.control).toBeUndefined();
  expect(fetch).toHaveBeenCalledTimes(1);
  noView.unmount();
  const valid = {
    ...declaration,
    phase: "idle",
    turn: "t",
    binding: "s-ticket",
    viewId: "v",
    allowed: ["send"],
    sendState: "ready",
    operationStatus: { send: ready },
    draftScope,
  } as const;
  const inconsistent = { ...valid, operationStatus: { send: blocked } };
  expect(
    cliIntent(inconsistent as unknown as import("@/mobile/antigravity/api").ControlView)
  ).toBeNull();
  for (const bad of [
    inconsistent,
    { ...valid, sendState: "body_only" },
    { ...valid, sessionId: "other" },
    { ...valid, form: "app" },
    { ...valid, operationStatus: { send: { ...ready, availability: "maybe" } } },
    { ...valid, operationStatus: { send: { ...ready, reasonCode: "turn_unknown" } } },
    { ...valid, operationStatus: { send: { ...ready, recovery: "unexpected" } } },
  ]) {
    fetch.mockResolvedValueOnce(Response.json(bad));
    const hook = renderHook(() =>
      useControlView({ ...declaration, allowed: [], draftScope }, currentPairingEpoch(), vi.fn())
    );
    await waitFor(() => expect(hook.result.current.failed).toBe(true));
    expect(hook.result.current.control).toBeUndefined();
    hook.unmount();
  }
  for (const ok of [valid, { ...valid, operationStatus: undefined, sendState: undefined }]) {
    fetch.mockResolvedValueOnce(Response.json(ok));
    const hook = renderHook(() =>
      useControlView({ ...declaration, allowed: [], draftScope }, currentPairingEpoch(), vi.fn())
    );
    await waitFor(() => expect(cliIntent(hook.result.current.control)).toBe("send"));
    hook.unmount();
  }
  for (const control of [
    { ...declaration, sessionId: "other" },
    { ...declaration, hostId: "other" },
  ]) {
    fetch.mockResolvedValueOnce(
      Response.json({ ...page, antigravity: { ...page.antigravity, control } })
    );
    const isolated = await read();
    expect(isolated.antigravity?.control).toBeUndefined();
    expect(isolated.antigravity?.operationStatus).toBeUndefined();
    expect(isolated.antigravity?.draftScope).toBeUndefined();
    expect(isolated.messages[0].content).toBe("shadow");
  }
  fetch.mockResolvedValueOnce(
    Response.json({
      ...page,
      antigravity: { ...page.antigravity, operationStatus: { send: ready } },
    })
  );
  const stripped = (await read()).antigravity;
  expect(stripped).not.toMatchObject({ operationStatus: { send: ready } });
  fetch.mockResolvedValueOnce(Response.json({ ...page, hostId: "foreign" }));
  await expect(read()).rejects.toMatchObject({ status: 409 });
  for (const status of [403, 503]) {
    fetch.mockResolvedValueOnce(new Response(null, { status }));
    await expect(read()).rejects.toMatchObject({ status });
  }
});

it("agy_r6_t07_03_explain_readonly discards stale grants and distinguishes failures", async () => {
  const { useControlView } = await import("@/mobile/antigravity/useControlView");
  const { currentPairingEpoch } = await import("@/mobile/pairing-epoch");
  type View = import("@/mobile/antigravity/api").ControlView;
  const decl: View = {
    hostId: "host",
    sessionId: "agy:cli:1:17:root",
    phase: "unknown",
    form: "cli",
    draftScope: "a".repeat(64),
    allowed: [],
  };
  const ready = {
    ...decl,
    phase: "idle",
    turn: "1",
    binding: "s-token",
    viewId: "v",
    allowed: ["send"],
    sendState: "ready",
    operationStatus: {
      send: { availability: "ready", reasonCode: "ready", recovery: "none", generationRef: "g1" },
    },
  };
  const expire = vi.fn();
  const fetch = vi.fn(async () => Response.json(ready));
  vi.stubGlobal("fetch", fetch);
  const hook = renderHook(
    ({ declaration }: { declaration?: View }) =>
      useControlView(declaration, currentPairingEpoch(), expire),
    { initialProps: { declaration: decl } as { declaration?: View } }
  );
  await waitFor(() => expect(hook.result.current.control?.allowed).toEqual(["send"]));
  hook.rerender({});
  expect(hook.result.current.control).toBeUndefined();
  expect(hook.result.current.display).toBeUndefined();
  fetch.mockResolvedValueOnce(Response.json({ ...ready, draftScope: undefined }));
  hook.rerender({ declaration: decl });
  await waitFor(() => expect(hook.result.current.failed).toBe(true));
  expect(hook.result.current.control).toBeUndefined();
  expect(hook.result.current).toMatchObject({ failureReason: "invalid_response" });
  fetch.mockResolvedValueOnce(new Response(null, { status: 503 }));
  act(() => window.dispatchEvent(new Event("online")));
  await waitFor(() => expect(hook.result.current).toMatchObject({ failureReason: "unavailable" }));
  expect(hook.result.current.control).toBeUndefined();
  expect(expire).not.toHaveBeenCalled();
  fetch.mockResolvedValueOnce(Response.json({ reasonCode: "target_hidden" }, { status: 403 }));
  act(() => window.dispatchEvent(new Event("online")));
  await waitFor(() => expect(expire).toHaveBeenCalledWith(false, true));
  hook.unmount();
});

it("agy_r6_t07_f1 asymmetric draft scope and stale signatures revoke the old ticket", async () => {
  const { fetchSessionMessages } = await import("@/mobile/api");
  const { useControlView } = await import("@/mobile/antigravity/useControlView");
  const { currentPairingEpoch } = await import("@/mobile/pairing-epoch");
  type V = import("@/mobile/antigravity/api").ControlView;
  const a = "a".repeat(64),
    b = "b".repeat(64);
  const decl: V = {
    hostId: "h",
    sessionId: "s",
    form: "cli",
    phase: "unknown",
    allowed: [],
    reason: "antigravity_read_only",
  };
  const fetch = vi.fn(async () => new Promise<Response>(() => {}));
  vi.stubGlobal("fetch", fetch);
  for (const [outer, inner] of [
    [a, undefined],
    [undefined, b],
    [a, b],
  ]) {
    fetch.mockResolvedValueOnce(
      Response.json({
        hostId: "h",
        antigravity: {
          form: "cli",
          sessionId: "s",
          draftScope: outer,
          control: { ...decl, draftScope: inner },
        },
        messages: [{ content: "kept" }],
      })
    );
    const page = await fetchSessionMessages("antigravity", "s", 1, { expectedHostId: "h" });
    expect.soft(page.messages[0].content).toBe("kept");
    expect.soft(page.antigravity?.control).toBeUndefined();
    expect.soft(page.antigravity?.draftScope).toBeUndefined();
  }
  for (const next of [
    { checkScope: "new" },
    { binding: "changed" },
    { reason: "other" },
    { draftScope: b },
  ]) {
    fetch.mockResolvedValueOnce(
      Response.json({
        ...decl,
        reason: undefined,
        viewId: "v",
        binding: "s-first",
        turn: "t",
        phase: "idle",
        allowed: ["send"],
        checkScope: "old",
      })
    );
    const hook = renderHook((v: V) => useControlView(v, currentPairingEpoch(), vi.fn()), {
      initialProps: { ...decl, checkScope: "old" } as V,
    });
    await waitFor(() => expect(hook.result.current.control?.allowed).toEqual(["send"]));
    hook.rerender({ ...decl, checkScope: "old", ...next });
    expect.soft(hook.result.current.control).toBeUndefined();
    hook.unmount();
  }
});
it("agy_r6_t07_f1 contradictory whole view never enables send or approval", async () => {
  const { consistentOperations } = await import("@/mobile/antigravity/api");
  type V = import("@/mobile/antigravity/api").ControlView;
  const ready = {
    availability: "ready",
    reasonCode: "ready",
    recovery: "none",
    generationRef: "g1",
  } as const;
  const v: V = {
    form: "cli",
    hostId: "host",
    sessionId: "s",
    binding: "s-token",
    turn: "turn",
    viewId: "v",
    phase: "idle",
    allowed: ["send"],
    sendState: "ready",
    operationStatus: { send: ready },
  };
  for (const reason of [
    "dev_test_required",
    "antigravity_read_only",
    "takeover_disabled",
    "unknown_code",
  ])
    expect.soft(consistentOperations({ ...v, reason })).toBe(false);
  const approve: V = {
    ...v,
    binding: "d-token",
    phase: "blocked",
    allowed: ["approve"],
    sendState: "window_busy",
    operationStatus: { approve: ready },
    pending: {
      id: "x",
      turn: "turn",
      revision: "1",
      summary: "inspect",
      choices: ["approve"],
      type: "permission",
      questions: [],
    },
  };
  expect(consistentOperations(approve)).toBe(true);
  for (const sendState of ["unpaired", "takeover_disabled"] as const)
    expect.soft(consistentOperations({ ...approve, sendState })).toBe(false);
  expect
    .soft(consistentOperations({ ...approve, operationStatus: undefined, sendState: "unpaired" }))
    .toBe(false);
});

it("agy_r6_t07_f1 forwards known service outcomes without granting an operation", async () => {
  const { parseOperations } = await import("@/mobile/antigravity/operationStatus");
  for (const reasonCode of [
    "service_not_started",
    "service_starting",
    "service_unreachable",
    "service_changed",
    "service_unverified",
    "auth_timeout",
    "auth_rejected",
  ]) {
    const send = { availability: "unknown", reasonCode, recovery: "recheck", generationRef: "g1" };
    expect(parseOperations({ send }, true)).toEqual({ send });
    expect(parseOperations({ send: { ...send, availability: "ready" } })).toBeUndefined();
  }
});

it.each(["send", "approve"] as const)(
  "agy_r6_t07_f2 %s cannot revive after an A-B-A declaration change",
  async (kind) => {
    const { useControlView } = await import("@/mobile/antigravity/useControlView");
    const { currentPairingEpoch } = await import("@/mobile/pairing-epoch");
    type V = import("@/mobile/antigravity/api").ControlView;
    const decl: V = {
      hostId: "host",
      sessionId: "selected",
      form: "cli",
      phase: "unknown",
      allowed: [],
      reason: "antigravity_read_only",
      draftScope: "a".repeat(64),
      checkScope: "b".repeat(64),
      currentMode: "normal",
    };
    const grant: V = {
      ...decl,
      reason: undefined,
      viewId: "v",
      turn: "t",
      binding: kind === "send" ? "s-original" : "d-original",
      phase: kind === "send" ? "idle" : "blocked",
      allowed: [kind],
      pending:
        kind === "send"
          ? undefined
          : {
              id: "req",
              revision: "r",
              turn: "t",
              summary: "check",
              choices: ["approve"],
              type: "permission",
              questions: [],
            },
    };
    for (const patch of [
      { draftScope: "c".repeat(64) },
      { checkScope: "c".repeat(64) },
      { currentMode: "plan" },
      { modeRevision: "m2" },
    ]) {
      const fetch = vi
        .fn(async () => new Promise<Response>(() => {}))
        .mockResolvedValueOnce(Response.json(grant));
      vi.stubGlobal("fetch", fetch);
      const hook = renderHook((v: V) => useControlView(v, currentPairingEpoch(), vi.fn()), {
        initialProps: decl,
      });
      await waitFor(() => expect(hook.result.current.control?.binding).toBe(grant.binding));
      hook.rerender({ ...decl });
      expect(fetch).toHaveBeenCalledTimes(1);
      expect(hook.result.current.control?.binding).toBe(grant.binding);
      hook.rerender({ ...decl, ...patch });
      expect(hook.result.current.control).toBeUndefined();
      hook.rerender({ ...decl });
      expect(fetch).toHaveBeenCalledTimes(3);
      expect.soft(hook.result.current.control).toBeUndefined();
      expect.soft(hook.result.current.display).toBeUndefined();
      hook.unmount();
    }
  }
);

it("agy_r6_t07_f2 validates ticket classes and malformed optional identities on legacy and new responses", async () => {
  const { cliIntent, consistentOperations, pendingEnabled } =
    await import("@/mobile/antigravity/api");
  type V = import("@/mobile/antigravity/api").ControlView;
  const send: V = {
    hostId: "host",
    sessionId: "selected",
    form: "cli",
    phase: "idle",
    allowed: ["send"],
    binding: "opaque",
    viewId: "view",
  };
  for (const binding of ["opaque", "s-ticket", "q-combined"])
    expect(cliIntent({ ...send, binding })).toBe("send");
  for (const patch of [
    { binding: "a-old" },
    { binding: "d-old" },
    { binding: "   " },
    { turn: {} },
    { turn: null },
    { turn: " " },
    { viewId: [] },
    { checkScope: {} },
    { binding: 42 },
  ]) {
    const bad = { ...send, ...patch } as V;
    expect.soft(consistentOperations(bad)).toBe(false);
    expect.soft(cliIntent(bad)).toBeNull();
  }
  const approve: V = {
    ...send,
    phase: "blocked",
    allowed: ["approve"],
    turn: "t",
    pending: {
      id: "req",
      revision: "r",
      turn: "t",
      summary: "check",
      choices: ["approve"],
      type: "permission",
      questions: [],
    },
    operationStatus: {
      approve: {
        availability: "ready",
        reasonCode: "ready",
        recovery: "none",
        generationRef: "g1",
      },
    },
  };
  for (const binding of ["d-primary", "s-associated", "q-associated"])
    expect(pendingEnabled({ ...approve, binding }, approve.pending!, "approve")).toBe(true);
  for (const binding of ["a-ticket", "a-old"])
    expect.soft(pendingEnabled({ ...approve, binding }, approve.pending!, "approve")).toBe(false);
});

it("agy_r6_t07_f2 old replies cannot bypass an outer refusal or unresolved action", async () => {
  const { useControlView } = await import("@/mobile/antigravity/useControlView");
  const { currentPairingEpoch } = await import("@/mobile/pairing-epoch");
  type ReadStatus = import("@/mobile/antigravity/api").OperationStatus;
  type V = import("@/mobile/antigravity/api").ControlView;
  const decl: V = {
    hostId: "host",
    sessionId: "session",
    form: "cli",
    allowed: [],
    phase: "unknown",
    reason: "antigravity_read_only",
  };
  const needed: ReadStatus = {
    send: {
      availability: "needs_check",
      reasonCode: "check_required",
      recovery: "recheck",
      generationRef: "g1",
    },
  };
  const off: ReadStatus = {
    send: {
      availability: "blocked",
      reasonCode: "takeover_disabled",
      recovery: "setup",
      generationRef: "g2",
    },
  };
  const waiting: ReadStatus = {
    send: {
      availability: "needs_check",
      reasonCode: "action_pending",
      recovery: "verify_action",
      generationRef: "g3",
    },
  };
  const work: Array<(ticket: string) => void> = [];
  const network = vi.fn(
    () =>
      new Promise<Response>((resolve) =>
        work.push((binding) =>
          resolve(
            Response.json({
              hostId: "host",
              sessionId: "session",
              form: "cli",
              viewId: "v",
              binding,
              phase: "idle",
              allowed: ["send"],
            })
          )
        )
      )
  );
  vi.stubGlobal("fetch", network);
  const hook = renderHook(
    (read: ReadStatus) =>
      useControlView(decl, currentPairingEpoch(), vi.fn(), undefined, undefined, true, read),
    { initialProps: needed }
  );
  hook.rerender(off);
  expect(work.length).toBe(1);
  await act(async () => {
    work.shift()!("s-late");
  });
  expect(hook.result.current.control).toBeUndefined();
  hook.rerender(waiting);
  await act(async () => {
    work.shift()!("s-unresolved");
  });
  expect.soft(hook.result.current.control).toBeUndefined();
  hook.rerender(needed);
  await act(async () => {
    work.shift()!("s-fresh");
  });
  expect(hook.result.current.control?.binding).toBe("s-fresh");
  hook.unmount();
});

// T08 只在 HTTP 边界替换影子主机。真实详情、读取鉴权、签票、草稿和原动作核对一起运行。
async function draftHost() {
  const { default: i18n } = await import("@/i18n");
  await i18n.changeLanguage("zh");
  advancePairingEpoch();
  const hostId = "shadow-e07";
  const scenario = {
    reason: "contract_unknown",
    declared: false,
    weak: false,
    root: "a",
    version: 1,
    failed: 0,
    uncertain: false,
    readonly: false,
    archived: false,
    records: [] as string[],
    posts: [] as Record<string, unknown>[],
  };
  vi.stubGlobal("fetch", async (path: string, init?: RequestInit) => {
    const url = new URL(path, location.origin);
    const sessionId = url.searchParams.get("session_id");
    const draftScope = scenario.weak
      ? undefined
      : (sessionId === "A" ? scenario.root : "b").repeat(64);
    const target = { hostId, sessionId, form: "cli", draftScope };
    const decision = {
      availability: "unknown",
      reasonCode: scenario.reason,
      recovery: "recheck",
      generationRef: "g1",
    };
    scenario.records.push(url.pathname.split("/").pop()!);
    if (init?.method === "POST") {
      const data = JSON.parse(String(init.body));
      scenario.posts.push(data);
      return Response.json({
        hostId,
        sessionId: data.sessionId,
        actionId: data.actionId,
        state: "accepted",
      });
    }
    if (url.pathname.endsWith("/session-messages/guarded"))
      return Response.json({
        hostId,
        antigravity: {
          sessionId,
          form: "cli",
          draftScope,
          reason: "recorded",
          pending: false,
          archiveVersion: scenario.archived ? "old" : undefined,
          capabilities: { read: true },
          operationStatus: scenario.declared ? undefined : { send: decision },
          control: scenario.declared
            ? { ...target, phase: "unknown", allowed: [], reason: "antigravity_read_only" }
            : undefined,
        },
        messages: [
          { seq: 0, role: "user", kind: "user", content: "hi" },
          { seq: 1, role: "assistant", kind: "assistant", content: "Hello " + sessionId },
        ],
        files: [],
      });
    if (url.pathname.endsWith("/view")) {
      if (scenario.failed === 403)
        return Response.json({ reasonCode: "target_hidden" }, { status: 403 });
      if (scenario.failed === -403) return new Response(null, { status: 403 });
      if (scenario.failed) return new Response(null, { status: scenario.failed });
      if (scenario.readonly)
        return Response.json({
          ...target,
          phase: "unknown",
          allowed: [],
          sendState: "window_unverified",
          operationStatus: { send: decision },
        });
      return Response.json({
        ...target,
        phase: "idle",
        allowed: ["send"],
        viewId: "original-" + scenario.version,
        binding: "s-ticket-" + scenario.version,
        turn: "turn",
        sendState: "ready",
        operationStatus: {
          send: { ...decision, availability: "ready", reasonCode: "ready", recovery: "none" },
        },
      });
    }
    if (url.pathname.endsWith("/receipt"))
      return Response.json({
        hostId,
        sessionId,
        actionId: url.searchParams.get("action_id"),
        state: "observed",
      });
    if (url.pathname.endsWith("/channel")) return Response.json({ via: "lan", limited: false });
    return new Response(null, { status: 404 });
  });
  const detail = (id = "A", refreshSignal = 0, detail = false) => (
    <SessionDetail
      session={
        {
          id,
          agentType: "antigravity",
          form: "cli",
          status: "idle",
          pid: 17,
          projectPath: "/same",
          statusUncertain: scenario.uncertain,
        } as Session
      }
      expectedHostId={hostId}
      refreshSignal={refreshSignal}
      onBack={() => {}}
      presentation={{ conversation: true, detail }}
    />
  );
  return { scenario, detail, hostId };
}
const draftSend = () => screen.getByRole("button", { name: "发送" });
const draftReason = () => screen.getByTestId("agy-send-unavailable");

it("agy_r6_t08_01_hi_draft", async () => {
  const { scenario, detail } = await draftHost();
  const page = render(detail());
  expect(await screen.findByText("hi")).toBeVisible();
  expect(screen.getByText("Hello A")).toBeVisible();
  const editor = screen.getByRole("textbox");
  expect(editor).toBeEnabled();
  expect(draftReason()).toHaveTextContent(/仅本地草稿.*兼容/);
  expect(editor.closest("footer")).toContainElement(draftReason());
  fireEvent.compositionStart(editor);
  fireEvent.change(editor, { target: { value: "本地测试文字" } });
  fireEvent.keyDown(editor, { key: "Enter", isComposing: true });
  fireEvent.compositionEnd(editor);
  fireEvent.keyDown(editor, { key: "Enter", ctrlKey: true });
  fireEvent.keyDown(editor, { key: "Enter", metaKey: true });
  const files = [new File(["x"], "draft.txt")];
  fireEvent.paste(editor, { clipboardData: { files } });
  fireEvent.drop(editor, { dataTransfer: { files } });
  fireEvent.click(draftSend());
  expect(draftSend()).toBeDisabled();
  expect(editor).toHaveValue("本地测试文字");
  expect(JSON.stringify([sessionStorage, localStorage])).not.toContain("本地测试文字");
  scenario.uncertain = true;
  scenario.reason = "turn_unknown";
  await act(async () => page.rerender(detail("A", 1)));
  expect(draftReason()).toHaveTextContent(/回合/);
  expect(editor).toHaveValue("本地测试文字");
  expect(scenario.records).not.toContain("view");
  scenario.declared = true;
  scenario.uncertain = false;
  scenario.readonly = true;
  scenario.reason = "config_root_unverified";
  await act(async () => page.rerender(detail("A", 2)));
  expect(draftReason()).toHaveTextContent(/相同配置/);
  expect(draftReason()).not.toHaveTextContent(/版本/);
  scenario.failed = 503;
  await act(async () => fireEvent.click(screen.getByRole("button", { name: "重新检查" })));
  expect(draftReason()).toHaveAttribute("data-reason", "unavailable");
  expect(screen.getByRole("textbox")).toBe(editor);
  expect(draftSend()).toBeDisabled();
  expect(scenario.posts).toHaveLength(0);
  expect(scenario.records.every((x) => ["guarded", "view", "channel"].includes(x))).toBe(true);
  scenario.archived = true;
  await act(async () => page.rerender(detail("A", 3)));
  expect(screen.queryByRole("textbox")).toBeNull();
});

it("agy_r6_t08_02_rebind", async () => {
  const { scenario, detail } = await draftHost();
  const page = render(detail());
  await screen.findByText("Hello A");
  const editor = screen.getByRole("textbox");
  editor.focus();
  fireEvent.change(editor, { target: { value: "same-window" } });
  await act(async () => page.rerender(detail("A", 1, true)));
  await act(async () => fireEvent.blur(window));
  scenario.declared = true;
  await act(async () => fireEvent.focus(window));
  expect(draftSend()).toBeEnabled();
  expect(editor).toHaveFocus();
  fireEvent.offline(window);
  expect(draftSend()).toBeDisabled();
  expect(editor).toHaveFocus();
  scenario.version++;
  await act(async () => fireEvent.online(window));
  expect(editor).toHaveFocus();
  expect(editor).toHaveValue("same-window");
  expect(draftSend()).toBeEnabled();
  expect(scenario.posts).toHaveLength(0);
  await act(async () => page.rerender(detail("B")));
  expect(screen.getByRole("textbox")).toHaveValue("");
  await act(async () => page.rerender(detail()));
  expect(screen.getByRole("textbox")).toHaveValue("same-window");
  expect(scenario.posts).toHaveLength(0);
  await act(async () => fireEvent.click(draftSend()));
  expect(scenario.posts).toEqual([
    expect.objectContaining({ binding: "s-ticket-2", text: "same-window", sessionId: "A" }),
  ]);
});

it("agy_r6_t08_02_rebind weak read requires explicit retrieval", async () => {
  const { scenario, detail } = await draftHost();
  scenario.weak = true;
  const page = render(detail());
  await screen.findByText("Hello A");
  const interim = screen.getByRole("textbox");
  fireEvent.change(interim, { target: { value: "weak-text" } });
  expect(interim).toHaveValue("weak-text");
  const files = [new File(["x"], "test.txt")];
  const uploads = vi.spyOn(XMLHttpRequest.prototype, "send");
  fireEvent.paste(interim, { clipboardData: { files } });
  fireEvent.drop(interim, { dataTransfer: { files } });
  fireEvent.click(draftSend());
  expect(draftSend()).toBeDisabled();
  expect(uploads).not.toHaveBeenCalled();
  expect(scenario.posts).toHaveLength(0);
  scenario.weak = false;
  scenario.declared = true;
  await act(async () => fireEvent.click(screen.getByRole("button", { name: "重新检查" })));
  expect(screen.getByRole("textbox")).toHaveValue("");
  expect(draftSend()).toBeDisabled();
  fireEvent.click(screen.getByRole("button", { name: "取回本页草稿" }));
  expect(screen.getByRole("textbox")).toHaveValue("weak-text");
  expect(draftSend()).toBeEnabled();
  expect(scenario.posts).toHaveLength(0);
  await act(async () => page.rerender(detail("B")));
  expect(screen.queryByRole("button", { name: "取回本页草稿" })).toBeNull();
});

it("agy_r6_t08_03_hidden_scope", async () => {
  const { scenario, detail, hostId } = await draftHost();
  const { prefix, remember, recall } = await import("@/mobile/antigravity/markers");
  const { currentPairingEpoch } = await import("@/mobile/pairing-epoch");
  const question = JSON.stringify([
    currentPairingEpoch(),
    hostId,
    "B",
    "original-1",
    "turn",
    "q",
    "rev",
    "scope",
  ]);
  const { writePendingSlot, readPendingSlot } = await import("@/mobile/antigravity/pendingDrafts");
  const key = (sid: string) => prefix + JSON.stringify([hostId, sid, "cli", "send", "original-1"]);
  scenario.declared = true;
  const page = render(detail("B"));
  await screen.findByText("Hello B");
  fireEvent.change(await screen.findByRole("textbox"), { target: { value: "draft-B" } });
  await act(async () => page.rerender(detail()));
  fireEvent.change(await screen.findByRole("textbox"), { target: { value: "draft-A" } });
  await act(async () => {
    remember(key("A"), "action-A");
    remember(key("B"), "action-B");
    writePendingSlot(question, { feedback: "local-answer-B" });
  });
  scenario.failed = 403;
  await act(async () => fireEvent.focus(window));
  expect(screen.queryByText("Hello A")).toBeNull();
  expect(screen.queryByRole("textbox")).toBeNull();
  expect(screen.queryByRole("button", { name: "核对送达" })).toBeNull();
  expect(screen.queryByTestId("agy-confirm-observed")).toBeNull();
  expect(readPendingSlot(question)?.feedback).toBe("local-answer-B");
  expect(recall(key("B"))).toBe("action-B");
  scenario.failed = 503;
  await act(async () => page.rerender(detail("B")));
  expect(screen.getByRole("button", { name: "核对送达" })).toBeVisible();
  expect(screen.getByRole("textbox")).toHaveValue("draft-B");
  fireEvent.change(screen.getByRole("textbox"), { target: { value: "new-B" } });
  expect(draftSend()).toBeDisabled();
  scenario.failed = -403;
  await act(async () => fireEvent.focus(window));
  expect(readPendingSlot(question)).toBeUndefined();
  expect(recall(key("B"))).toBeFalsy();
  expect(screen.queryByRole("textbox")).toBeNull();
  scenario.failed = 0;
  await act(async () => fireEvent.focus(window));
  expect(screen.queryByRole("textbox")).toBeNull();
  await act(async () => advancePairingEpoch());
  await act(async () => page.rerender(detail()));
  expect(screen.getByRole("textbox")).toHaveValue("");
  expect(scenario.posts).toHaveLength(0);
});

it("agy_r6_t08_04_app_link", async () => {
  const { default: i18n } = await import("@/i18n");
  await i18n.changeLanguage("zh");
  const url = "https://antigravity.google.com/r/demo";
  let reply = () => Response.json({ hostId: "app-host", officialUrl: url });
  const fetch = vi.fn(async (_path: string, _init?: RequestInit) => reply());
  vi.stubGlobal("fetch", fetch);
  const app = (pid: number, host = "app-host") => (
    <SessionDetail
      session={{ id: "app", agentType: "antigravity", form: "app", status: "idle", pid } as Session}
      expectedHostId={host}
      windowDetached
      onBack={() => {}}
    />
  );
  const page = render(app(1));
  const link = () => screen.queryByRole("button", { name: /官方/ });
  await waitFor(() => expect(link()).toBeVisible());
  expect(screen.queryByRole("textbox")).toBeNull();
  reply = () => Response.json({ hostId: "app-host" });
  await act(async () => page.rerender(app(2)));
  expect(link()).toBeNull();
  expect(sessionStorage.getItem("tuvis.agy.official.app-host")).toBeNull();
  reply = () => Response.json({ hostId: "app-host", officialUrl: url });
  await act(async () => page.rerender(app(3)));
  expect(link()).toBeVisible();
  reply = () => new Response(null, { status: 403 });
  await act(async () => advancePairingEpoch());
  expect(link()).toBeNull();
  await act(async () => page.rerender(app(4, "other-host")));
  expect(link()).toBeNull();
  expect(screen.queryByRole("textbox")).toBeNull();
  expect(
    fetch.mock.calls.every(
      ([, init]: [string?, RequestInit?]) => !init?.method || init.method === "GET"
    )
  ).toBe(true);
});

it("agy_r6_t08_01_hi_draft distinguishes presentation, editing and clicks in diagnostics", async () => {
  const test = setupTraceReader();
  try {
    render(traceReader("SENTINEL-no-view"));
    const box = await screen.findByRole("textbox");
    const before = await test.copy();
    expect(before.events).toContainEqual(
      expect.objectContaining({ node: "B3.05", event: "end", reason: "draft_only" })
    );
    fireEvent.change(box, { target: { value: "SENTINEL-unsubmitted-text" } });
    const edited = await test.copy();
    expect(edited.events).toContainEqual(
      expect.objectContaining({ node: "C1.02", event: "skip", reason: "local_only" })
    );
    expect(edited.events.some((e) => e.node === "C1.01")).toBe(false);
  } finally {
    test.restore();
  }
});

it("agy_r6_t08_02_rebind cannot carry a draft between roots or silently bind an interim weak edit", async () => {
  const { scenario, detail } = await draftHost();
  scenario.declared = true;
  const page = render(detail());
  const box = await screen.findByRole("textbox");
  await waitFor(() => expect(screen.queryByTestId("agy-send-unavailable")).toBeNull());
  fireEvent.change(box, { target: { value: "original" } });
  scenario.root = "c";
  await act(async () => page.rerender(detail("A", 1)));
  expect(screen.getByRole("textbox")).toHaveValue("");
  scenario.root = "a";
  await act(async () => page.rerender(detail("A", 2)));
  expect(screen.getByRole("textbox")).toHaveValue("original");
  scenario.weak = true;
  scenario.declared = false;
  await act(async () => page.rerender(detail("A", 3)));
  expect(screen.getByRole("textbox")).toHaveValue("");
  fireEvent.change(screen.getByRole("textbox"), { target: { value: "unverified" } });
  scenario.weak = false;
  scenario.declared = true;
  await act(async () => page.rerender(detail("A", 4)));
  expect(screen.getByRole("textbox")).toHaveValue("original");
  fireEvent.change(screen.getByRole("textbox"), { target: { value: "" } });
  fireEvent.click(screen.getByRole("button", { name: "取回本页草稿" }));
  expect(screen.getByRole("textbox")).toHaveValue("unverified");
  expect(scenario.posts).toHaveLength(0);
});

it("agy_r6_t08_03_hidden_scope structured manual denial never revokes another card", async () => {
  const { scenario, detail, hostId } = await draftHost();
  const { prefix, remember, recall } = await import("@/mobile/antigravity/markers");
  const key = (sid: string) => prefix + JSON.stringify([hostId, sid, "cli", "send", "original-1"]);
  const base = globalThis.fetch;
  vi.stubGlobal("fetch", async (path: string, init?: RequestInit) =>
    path.endsWith("/confirm")
      ? Response.json({ reasonCode: "target_hidden" }, { status: 403 })
      : base(path, init)
  );
  scenario.declared = true;
  remember(key("A"), "old-A");
  remember(key("B"), "old-B");
  render(detail());
  const confirm = await screen.findByTestId("agy-confirm-observed");
  await act(async () => fireEvent.click(confirm));
  expect(screen.queryByText("Hello A")).toBeNull();
  expect(screen.queryByRole("textbox")).toBeNull();
  expect(recall(key("B"))).toBe("old-B");
  expect(recall(key("A"))).toBe("old-A");
});

it.each(["readonly", "takeover_disabled", "decision"])(
  "agy_r6_t08_03_hidden_scope fix1 cold marker %s",
  async (mode) => {
    const { scenario, detail, hostId } = await draftHost();
    const { prefix, remember, recall } = await import("@/mobile/antigravity/markers");
    const key = prefix + JSON.stringify([hostId, "A", "cli", "send", "original-1"]);
    remember(key, "cold-action");
    scenario.declared = true;
    const gets: string[] = [];
    const base = globalThis.fetch;
    vi.stubGlobal("fetch", async (path: string, init?: RequestInit) => {
      const url = new URL(path, location.origin);
      if (url.pathname.endsWith("/receipt")) gets.push(url.searchParams.get("action_id")!);
      const response = await base(path, init);
      if (url.pathname.endsWith("/guarded") && mode === "takeover_disabled") {
        const page = await response.json();
        page.antigravity.operationStatus = {
          send: {
            availability: "blocked",
            reasonCode: mode,
            recovery: "setup",
            generationRef: "g",
          },
        };
        return Response.json(page);
      }
      if (url.pathname.endsWith("/view")) {
        const view = {
          hostId,
          sessionId: "A",
          form: "cli",
          draftScope: "a".repeat(64),
          viewId: "original-1",
          phase: "blocked",
          allowed: [],
          sendState: "action_pending",
        };
        return Response.json(
          mode === "decision"
            ? {
                ...view,
                binding: "d-ticket",
                allowed: ["approve"],
                turn: "current",
                pending: {
                  turn: "current",
                  type: "permission",
                  id: "p",
                  revision: "1",
                  summary: "current request",
                  choices: ["approve"],
                  questions: [],
                },
              }
            : view
        );
      }
      return response;
    });
    await act(async () => {
      render(detail());
    });
    expect(scenario.records.includes("view")).toBe(mode !== "takeover_disabled");
    expect.soft(screen.queryByRole("button", { name: "允许一次" })).toBeNull();
    expect.soft(gets).toEqual(["cold-action"]);
    expect(screen.getByTestId("agy-confirm-observed")).toBeEnabled();
    fireEvent.change(screen.getByRole("textbox"), { target: { value: "next draft" } });
    fireEvent.click(draftSend());
    expect(draftSend()).toBeDisabled();
    expect(recall(key)).toBe("cold-action");
    expect(scenario.posts).toHaveLength(0);
  }
);

it.each([
  ["cli", true],
  ["cli", false],
  ["app", true],
  ["app", false],
] as const)(
  "agy_r6_t08_03_hidden_scope fix1 detached %s structured %s",
  async (form, structured) => {
    const { hostId } = await draftHost();
    const { prefix, remember, recall } = await import("@/mobile/antigravity/markers");
    const key = (id: string) => prefix + JSON.stringify([hostId, id, form, "send", "original-1"]);
    remember(key("A"), "old-A");
    remember(key("B"), "old-B");
    const gets: string[] = [];
    const methods: string[] = [];
    vi.stubGlobal("fetch", async (path: string, init?: RequestInit) => {
      methods.push(init?.method ?? "GET");
      const url = new URL(path, location.origin);
      if (url.pathname.endsWith("/receipt")) {
        gets.push(url.searchParams.get("action_id")!);
        return structured
          ? Response.json({ reasonCode: "target_hidden" }, { status: 403 })
          : new Response(null, { status: 403 });
      }
      return Response.json({ hostId });
    });
    await act(async () => {
      render(
        <SessionDetail
          session={{ id: "A", agentType: "antigravity", form, status: "idle" } as Session}
          expectedHostId={hostId}
          windowDetached
          onBack={() => {}}
        />
      );
    });
    expect(gets).toEqual(["old-A"]);
    expect(recall(key("B"))).toBe(structured ? "old-B" : undefined);
    expect(recall(key("A"))).toBe(structured ? "old-A" : undefined);
    expect(screen.queryByRole("textbox")).toBeNull();
    expect(screen.queryByTestId("agy-confirm-not-observed")).toBeNull();
    expect(screen.queryByRole("button", { name: "核对送达" })).toBeNull();
    expect(methods.every((m) => m === "GET")).toBe(true);
  }
);

it("agy_r6_t08_02_rebind fix1 legacy declaration loss isolates interim edits", async () => {
  const { scenario, detail } = await draftHost();
  scenario.weak = true;
  scenario.declared = true;
  const page = render(detail());
  await screen.findByText("Hello A");
  await waitFor(() => expect(screen.queryByTestId("agy-send-unavailable")).toBeNull());
  const editor = screen.getByRole("textbox");
  fireEvent.change(editor, { target: { value: "old-verified" } });
  await act(async () => fireEvent.blur(window));
  expect(editor).toHaveValue("old-verified");
  await act(async () => fireEvent.focus(window));
  expect(screen.getByRole("textbox")).toBe(editor);
  scenario.declared = false;
  await act(async () => page.rerender(detail("A", 1)));
  const interim = screen.getByRole("textbox");
  expect.soft(interim).toHaveValue("");
  fireEvent.change(interim, { target: { value: "unverified-edit" } });
  fireEvent.click(draftSend());
  expect(draftSend()).toBeDisabled();
  scenario.declared = true;
  await act(async () => page.rerender(detail("A", 2)));
  expect(screen.getByRole("textbox")).toHaveValue("old-verified");
  fireEvent.change(screen.getByRole("textbox"), { target: { value: "" } });
  fireEvent.click(screen.getByRole("button", { name: "取回本页草稿" }));
  expect(screen.getByRole("textbox")).toHaveValue("unverified-edit");
  expect(scenario.posts).toHaveLength(0);
});

it("agy_r6_t08_02_rebind fix1 late composition cannot mutate a replacement window", async () => {
  const { scenario, detail } = await draftHost();
  const page = render(detail());
  const old = await screen.findByRole("textbox");
  fireEvent.compositionStart(old);
  fireEvent.change(old, { target: { value: "旧窗" } });
  scenario.root = "c";
  await act(async () => page.rerender(detail("A", 1)));
  const next = screen.getByRole("textbox");
  fireEvent.change(next, { target: { value: "新窗" } });
  fireEvent.compositionEnd(old, { data: "迟到" });
  fireEvent.change(old, { target: { value: "迟到" } });
  expect(next).toHaveValue("新窗");
  expect(next).not.toBe(old);
  expect(scenario.posts).toHaveLength(0);
});

it.each([false, true])(
  "agy_r6_t08_02_rebind fix1 old action settles its own draft only, edited %s",
  async (edited) => {
    const { scenario, detail, hostId } = await draftHost();
    scenario.declared = true;
    const base = globalThis.fetch;
    vi.stubGlobal("fetch", async (path: string, init?: RequestInit) => {
      if (path.endsWith("/confirm")) {
        const body = JSON.parse(String(init?.body));
        return Response.json({
          hostId,
          sessionId: "A",
          actionId: body.actionId,
          state: "observed",
          manualConfirmed: true,
        });
      }
      return base(path, init);
    });
    const page = render(detail());
    const box = await screen.findByRole("textbox");
    fireEvent.change(box, { target: { value: "sent-A" } });
    await waitFor(() => expect(draftSend()).toBeEnabled());
    await act(async () => fireEvent.click(draftSend()));
    if (edited) {
      fireEvent.change(box, { target: { value: "different" } });
      fireEvent.change(box, { target: { value: "sent-A" } });
    }
    scenario.root = "c";
    scenario.version++;
    await act(async () => page.rerender(detail("A", 1)));
    const replacement = screen.getByRole("textbox");
    fireEvent.change(replacement, { target: { value: "future-C" } });
    await act(async () => fireEvent.click(screen.getByRole("button", { name: "核对送达" })));
    await act(async () => fireEvent.click(screen.getByTestId("agy-confirm-observed")));
    expect(screen.getByRole("textbox")).toHaveValue("future-C");
    scenario.root = "a";
    scenario.version = 1;
    await act(async () => page.rerender(detail("A", 2)));
    expect(screen.getByRole("textbox")).toHaveValue(edited ? "sent-A" : "");
    if (!edited) expect(draftSend()).toBeDisabled();
    expect(scenario.posts).toHaveLength(1);
  }
);

it.each(["remove", "revoke"])(
  "agy_r6_t08_04_app_link fix1 detached late focus cannot undo %s",
  async (kind) => {
    const { hostId } = await draftHost();
    const key = "tuvis.agy.official." + hostId;
    const saved = () =>
      Response.json({ hostId, officialUrl: "https://antigravity.google.com/r/layout" });
    const open = vi.spyOn(window, "open").mockReturnValue(null);
    let release!: (r: Response) => void;
    let n = 0;
    vi.stubGlobal("fetch", async (path: string) => {
      if (!path.includes("/official?")) return Response.json({ hostId });
      n++;
      if (n === 1) return saved();
      if (n === 2)
        return new Promise<Response>((r) => {
          release = r;
        });
      return kind === "remove" ? Response.json({ hostId }) : new Response(null, { status: 403 });
    });
    await act(async () => {
      render(
        <SessionDetail
          session={{ id: "A", agentType: "antigravity", form: "app", status: "idle" } as Session}
          expectedHostId={hostId}
          windowDetached
          onBack={() => {}}
        />
      );
    });
    fireEvent.focus(window);
    await act(async () => fireEvent.click(screen.getByRole("button", { name: /官方/ })));
    expect(n).toBe(3);
    expect(open).toHaveBeenCalledExactlyOnceWith("about:blank", "_blank");
    expect(sessionStorage.getItem(key)).toBeNull();
    await act(async () => release(saved()));
    expect(sessionStorage.getItem(key)).toBeNull();
    expect(screen.queryByRole("button", { name: /官方/ })).toBeNull();
  }
);

it("agy_r6_t08_04_app_link fix1 repeated 409 without PID rechecks saved host link", async () => {
  const { hostId } = await draftHost();
  let checks = 0;
  vi.stubGlobal("fetch", async (path: string) => {
    if (path.includes("/official?")) {
      checks++;
      return Response.json({ hostId, officialUrl: "https://antigravity.google.com/r/layout" });
    }
    return new Response(null, { status: 409 });
  });
  const app = (refreshSignal: number) => (
    <SessionDetail
      session={{ id: "A", agentType: "antigravity", form: "app", status: "idle" } as Session}
      expectedHostId={hostId}
      refreshSignal={refreshSignal}
      onBack={() => {}}
    />
  );
  const page = render(app(0));
  expect(await screen.findByRole("button", { name: /官方/ })).toBeVisible();
  await act(async () => page.rerender(app(1)));
  expect(checks).toBe(2);
  expect(screen.getByRole("button", { name: /官方/ })).toBeVisible();
  expect(screen.queryByRole("textbox")).toBeNull();
});

it.each(["root_changed", "birth_changed"])(
  "agy_r6_t08_02_rebind fix2 legacy %s isolates edits until explicit retrieval",
  async (reason) => {
    const { scenario, detail } = await draftHost();
    scenario.weak = true;
    scenario.declared = true;
    const page = render(detail());
    await screen.findByText("Hello A");
    await waitFor(() => expect(screen.queryByTestId("agy-send-unavailable")).toBeNull());
    const original = screen.getByRole("textbox");
    fireEvent.change(original, { target: { value: "old-physical" } });
    expect(draftSend()).toBeEnabled();

    // 普通同范围刷新和失焦只撤销短期资格，保留物理稿和编辑节点。
    await act(async () => page.rerender(detail("A", 1)));
    await act(async () => fireEvent.blur(window));
    expect(screen.getByRole("textbox")).toBe(original);
    expect(original).toHaveValue("old-physical");
    expect(draftSend()).toBeDisabled();
    await act(async () => fireEvent.focus(window));
    expect(screen.getByRole("textbox")).toBe(original);
    expect(draftSend()).toBeEnabled();

    // 声明仍在，但新 /view 已明确原窗失证，无 binding、viewId 或 draftScope。
    scenario.reason = reason;
    scenario.readonly = true;
    await act(async () => fireEvent.focus(window));
    expect(draftReason()).toHaveAttribute("data-reason", reason);
    const interim = screen.getByRole("textbox");
    expect.soft(interim).not.toBe(original);
    expect.soft(interim).toHaveValue("");
    fireEvent.change(interim, { target: { value: "new-unverified" } });
    fireEvent.click(draftSend());
    expect(draftSend()).toBeDisabled();
    expect(scenario.posts).toHaveLength(0);

    // 再次失焦不应回退到旧稿。物理票重获后也不得自动转移本页文字。
    await act(async () => fireEvent.blur(window));
    expect(screen.getByRole("textbox")).toBe(interim);
    expect(interim).toHaveValue("new-unverified");
    scenario.readonly = false;
    await act(async () => fireEvent.focus(window));
    const restored = screen.getByRole("textbox");
    expect(restored).toHaveValue("old-physical");
    expect(draftSend()).toBeEnabled();
    expect(screen.queryByRole("button", { name: "取回本页草稿" })).toBeNull();
    fireEvent.change(restored, { target: { value: "" } });
    fireEvent.click(screen.getByRole("button", { name: "取回本页草稿" }));
    expect(restored).toHaveValue("new-unverified");
    expect(draftSend()).toBeEnabled();
    expect(scenario.posts).toHaveLength(0);
  }
);

it("agy_r6_t11_05_same_intent", async () => {
  const ids = vi.spyOn(await import("@/mobile/codexIpcApi"), "newActionId");
  const { result, network } = renderTraceAction();
  let lose!: () => void;
  let actionId = "";
  network.mockImplementation(async (input: string, init?: RequestInit) => {
    if (init?.method === "POST") {
      actionId = JSON.parse(String(init.body)).actionId;
      return new Promise<Response>((_, reject) => {
        lose = () => reject(new TypeError("offline"));
      });
    }
    expect(new URL(input, location.origin).searchParams.get("action_id")).toBe(actionId);
    return Response.json({
      hostId: "SENTINEL-host",
      sessionId: "SENTINEL-session",
      actionId,
      state: "checking",
    });
  });
  let first!: Promise<void>;
  await act(async () => {
    first = result.current.submit("s-ticket", "r6-probe");
    await result.current.submit("s-ticket", "r6-probe");
  });
  expect(network).toHaveBeenCalledTimes(1);
  expect(ids).toHaveBeenCalledTimes(1);
  await act(async () => {
    lose();
    await first;
  });
  await act(async () => {
    fireEvent.online(window);
  });
  expect(network.mock.calls.filter(([, init]) => init?.method === "POST")).toHaveLength(1);
  expect(network.mock.calls.some(([url]) => url.includes("receipt"))).toBe(true);
  expect(result.current.hasPendingSend()).toBe(true);
});

it("agy_r6_t11_05_same_intent_click_and_enter", async () => {
  const { scenario, detail, hostId } = await draftHost();
  scenario.declared = true;
  const original = globalThis.fetch;
  const ids: string[] = [];
  const queries: string[] = [];
  let lose!: () => void;
  vi.stubGlobal("fetch", async (path: string, init?: RequestInit) => {
    const url = new URL(path, location.origin);
    if (url.pathname.endsWith("/actions")) {
      ids.push(JSON.parse(String(init?.body)).actionId);
      return new Promise<Response>((_, reject) => {
        lose = () => reject(new TypeError("offline"));
      });
    }
    if (url.pathname.endsWith("/receipt")) {
      const id = url.searchParams.get("action_id")!;
      queries.push(id);
      return Response.json({ hostId, sessionId: "A", actionId: id, state: "checking" });
    }
    return original(path, init);
  });
  render(detail());
  await screen.findByText("Hello A");
  const editor = screen.getByRole("textbox");
  fireEvent.change(editor, { target: { value: "r6-probe" } });
  await waitFor(() => expect(draftSend()).toBeEnabled());
  const button = draftSend();
  await act(async () => {
    fireEvent.click(button);
    fireEvent.click(button);
    fireEvent.keyDown(editor, { key: "Enter", ctrlKey: true });
    fireEvent.keyDown(editor, { key: "Enter", metaKey: true });
  });
  expect(ids).toHaveLength(1);
  await act(async () => {
    lose();
  });
  await act(async () => {
    fireEvent.online(window);
  });
  await waitFor(() => expect(queries).toContain(ids[0]));
  expect(new Set(queries)).toEqual(new Set(ids));
  expect(ids).toHaveLength(1);
  expect(editor).toHaveValue("r6-probe");
});

it("agy_r6_t12_05_late A→B→A keeps evidence through 503, ignores old confirmation and protects retyped text", async () => {
  const { scenario, detail, hostId } = await draftHost();
  scenario.declared = true;
  const original = globalThis.fetch;
  const ids: string[] = [];
  let release!: () => void;
  let registered = false;
  let confirms = 0;
  const posts: string[] = [];
  vi.stubGlobal("fetch", async (path: string, init?: RequestInit) => {
    const url = new URL(path, location.origin);
    const reply = (actionId: string, manualConfirmed = false) =>
      Response.json({ hostId, sessionId: "A", actionId, state: "observed", manualConfirmed });
    if (url.pathname.endsWith("/actions")) {
      const { actionId } = JSON.parse(String(init?.body));
      posts.push(actionId);
      return reply(actionId);
    }
    if (url.pathname.endsWith("/confirm")) {
      confirms++;
      const { actionId } = JSON.parse(String(init?.body));
      return new Promise<Response>((resolve) => {
        release = () => resolve(reply(actionId, true));
      });
    }
    if (url.pathname.endsWith("/receipt")) {
      const id = url.searchParams.get("action_id")!;
      ids.push(id);
      return registered ? reply(id, true) : new Response(null, { status: 503 });
    }
    return original(path, init);
  });
  const page = render(detail());
  await screen.findByText("Hello A");
  const edit = (value: string) =>
    fireEvent.change(screen.getByRole("textbox"), { target: { value } });
  edit("first");
  await waitFor(() => expect(draftSend()).toBeEnabled());
  fireEvent.click(draftSend());
  fireEvent.click(await screen.findByTestId("agy-confirm-observed"));
  await waitFor(() => expect(confirms).toBe(1));
  edit("second");
  edit("first");
  page.rerender(detail("B"));
  await screen.findByText("Hello B");
  expect(screen.queryByTestId("agy-confirm-observed")).toBeNull();
  edit("other");
  scenario.version++;
  page.rerender(detail());
  await screen.findByText("Hello A");
  await waitFor(() => expect(ids).toContain(posts[0]));
  await act(async () => release());
  expect(screen.getByRole("textbox")).toHaveValue("first");
  expect(draftSend()).toBeDisabled();
  expect(screen.getByTestId("agy-confirm-observed")).toBeEnabled();
  registered = true;
  fireEvent.online(window);
  await waitFor(() => expect(draftSend()).toBeEnabled());
  expect(screen.getByRole("textbox")).toHaveValue("first");
  expect(posts).toHaveLength(1);
  expect(new Set(ids)).toEqual(new Set(posts));
  expect(confirms).toBe(1);
  page.rerender(detail("B"));
  await screen.findByText("Hello B");
  expect(screen.getByRole("textbox")).toHaveValue("other");
});
