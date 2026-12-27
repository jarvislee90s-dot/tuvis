import {
  act,
  renderHook,
  cleanup,
  fireEvent,
  render,
  screen,
  within,
} from "@testing-library/react";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { afterEach, expect, it, vi } from "vitest";
import SessionDetail from "@/mobile/SessionDetail";
import { advancePairingEpoch } from "@/mobile/pairing-epoch";
import { useAction } from "@/mobile/antigravity/useAction";
import { AgyTraceContext, createTrace, traceSummary } from "@/mobile/antigravity/trace";
import type { Session } from "@/types/session";
import i18n from "@/i18n";

const original = Object.getOwnPropertyDescriptor(navigator, "clipboard");
afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  if (original) Object.defineProperty(navigator, "clipboard", original);
  else Reflect.deleteProperty(navigator, "clipboard");
});

async function setup(first = "A", view?: object, echo = "match") {
  await i18n.changeLanguage("zh");
  advancePairingEpoch();
  vi.useFakeTimers();
  const hostId = "PRIVATE-host";
  const views: { headers: Headers; finish: () => void }[] = [];
  const pages: Headers[] = [];
  const files: Headers[] = [];
  const fetchMock = vi.fn(async (input: string, init?: RequestInit) => {
    const url = new URL(input, location.origin);
    const sessionId = url.searchParams.get("session_id");
    const target = { hostId, sessionId, form: sessionId === "app" ? "app" : "cli" };
    const headers = new Headers(init?.headers);
    if (url.pathname.endsWith("/channel")) return Response.json({ via: "lan", limited: false });
    if (url.pathname.endsWith("/view"))
      return new Promise<Response>((resolve) => {
        views.push({
          headers,
          finish: () =>
            resolve(
              Response.json(
                {
                  ...target,
                  phase: "unknown",
                  allowed: [],
                  reason: "peer_unverified",
                  sendState: "window_unverified",
                  extra: "PRIVATE-error",
                  ...view,
                },
                {
                  headers:
                    echo === "missing"
                      ? {}
                      : {
                          "X-Tuvis-Trace":
                            echo === "match" ? headers.get("X-Tuvis-Trace") || "" : echo,
                        },
                }
              )
            ),
        });
      });
    if (url.pathname.endsWith("/file")) {
      files.push(headers);
      return Response.json({ content: "PRIVATE-file", mime: "text/markdown", size: 12 });
    }
    pages.push(headers);
    return Response.json({
      hostId,
      files: [
        {
          path: "/PRIVATE-path/demo.md",
          lastSeq: 0,
          lastTs: null,
          hits: 1,
          modified: false,
          origin: "tool_write",
        },
      ],
      messages: [{ seq: 0, role: "assistant", kind: "assistant", content: "PRIVATE-answer" }],
      antigravity: {
        ...target,
        reason: "recorded",
        capabilities: { read: true },
        pending: false,
        officialUrl:
          sessionId === "app" ? "https://antigravity.google.com/r/PRIVATE-link" : undefined,
        control:
          sessionId === "none" || sessionId === "app"
            ? undefined
            : { ...target, phase: "unknown", allowed: [], reason: "antigravity_read_only" },
      },
    });
  });
  vi.stubGlobal("fetch", fetchMock);
  const detail = (id: string) => (
    <SessionDetail
      session={
        {
          id,
          agentType: "antigravity",
          form: id === "app" ? "app" : "cli",
          status: "idle",
          projectPath: "/PRIVATE-path",
          pid: 17,
        } as Session
      }
      expectedHostId={hostId}
      onBack={() => {}}
    />
  );
  const page = render(detail(first));
  await act(async () => {});
  let text = "";
  Object.defineProperty(navigator, "clipboard", {
    configurable: true,
    value: {
      writeText: async (v: string) => {
        text = v;
      },
    },
  });
  return {
    views,
    pages,
    files,
    change: (id: string) => act(async () => page.rerender(detail(id))),
    async copy() {
      const n = fetchMock.mock.calls.length;
      const box = screen.getByTestId("agy-trace");
      if (!box.hasAttribute("open")) fireEvent.click(box.querySelector("summary")!);
      text = "";
      await act(async () => {
        fireEvent.click(within(box).getByRole("button"));
      });
      expect(fetchMock.mock.calls).toHaveLength(n);
      expect(text).not.toContain("PRIVATE");
      return JSON.parse(text);
    },
  };
}

it("agy_r6_t14_03_trace_join never requested", async () => {
  const t = await setup("none");
  expect(t.views).toHaveLength(0);
  const s = await t.copy();
  expect(s.current).toMatchObject({
    status: "not_requested",
    node: "B3.02",
    reason: "no_declaration",
  });
  expect(screen.getByTestId("agy-trace")).toHaveTextContent("未发出控制查询");
});
it("agy_r6_t14_03_trace_join sent without receipt", async () => {
  const t = await setup();
  await act(async () => vi.advanceTimersByTimeAsync(8001).then(() => {}));
  expect(t.views).toHaveLength(1);
  const s = await t.copy();
  expect(s.current).toMatchObject({
    status: "no_receipt",
    node: "B3.03",
    reason: "request_timeout",
  });
  expect(screen.getByTestId("agy-trace")).toHaveTextContent("未见接收记录");
});
it("agy_r6_t14_03_trace_join peer refusal", async () => {
  const t = await setup();
  await act(async () => t.views[0].finish());
  const s = await t.copy();
  expect(s.current).toMatchObject({ status: "blocked", node: "B3.04", reason: "peer_unverified" });
  expect(s.firstFailure).toBe("B3.04");
  expect(screen.getByTestId("agy-trace")).toHaveTextContent("peer_unverified");
});
it("agy_r6_t14_03_trace_join late response after switching", async () => {
  const t = await setup();
  const traceId = t.views[0].headers.get("X-Tuvis-Trace");
  await t.change("none");
  const before = await t.copy();
  await act(async () => t.views[0].finish());
  const after = await t.copy();
  expect(after.queries).toContainEqual(
    expect.objectContaining({ traceId, status: "discarded", node: "B3.04" })
  );
  expect(before.queries).not.toContainEqual(
    expect.objectContaining({ traceId, status: "discarded" })
  );
  expect(after.current).toMatchObject({ status: "not_requested" });
  expect(after.current).toEqual(before.current);
});
it("agy_r6_t14_03_trace_join missing exit and superseded attempt", () => {
  advancePairingEpoch();
  const trace = createTrace();
  const first = trace.attempt().begin("B3.01");
  const next = trace.attempt().begin("B3.01");
  next.end("ok", null, "B3.02");
  next.context().begin("B3.02");
  first.end("blocked", "offline");
  const s = JSON.parse(traceSummary(trace));
  expect(s.current).toMatchObject({ attempt: 1, status: "open", node: "B3.02" });
  expect(s.firstFailure).toBeNull();
  expect(s.tree).toContainEqual(
    expect.objectContaining({
      node: "B3.01",
      children: [expect.objectContaining({ node: "B3.02", exit: null })],
    })
  );
});

it("agy_r6_t14_03_trace_join snapshot render and request references", async () => {
  const t = await setup();
  await act(async () => t.views[0].finish());
  await act(async () => {
    await vi.advanceTimersByTimeAsync(15001);
  });
  expect(t.views).toHaveLength(2);
  const s = await t.copy();
  const events = s.events as {
    node: string;
    event: string;
    parentSpanId: string;
    spanId: string;
    attempt: number;
    traceId: string;
    targetRef: string;
  }[];
  const snapshot = events.find((e) => e.node === "B1.02")!;
  expect(t.pages[0].get("X-Tuvis-Trace")).toBe(snapshot.traceId);
  expect(t.pages[0].get("X-Tuvis-Trace-Span")).toBe(snapshot.spanId);
  expect(events).toContainEqual(
    expect.objectContaining({
      node: "D2.02",
      event: "end",
      outcome: "ok",
      parentSpanId: snapshot.spanId,
    })
  );
  for (const [attempt, view] of t.views.entries()) {
    const sent = events.find((e) => e.node === "B3.02" && e.attempt === attempt)!;
    expect(view.headers.get("X-Tuvis-Trace-Span")).toBe(sent.spanId);
    expect(view.headers.get("X-Tuvis-Trace-Attempt")).toBe(String(attempt));
    expect(view.headers.get("X-Tuvis-Trace-Target")).toBe(sent.targetRef);
  }
});
it("agy_r6_t14_03_trace_join official click blocked without navigation", async () => {
  const popup = vi.spyOn(window, "open").mockReturnValue(null);
  const t = await setup("app");
  await act(async () => {
    fireEvent.click(screen.getByText("打开官方实例"));
  });
  expect(popup).toHaveBeenCalledWith("about:blank", "_blank");
  const s = await t.copy();
  expect(s.events).toContainEqual(
    expect.objectContaining({ node: "B2.02", event: "end", outcome: "blocked" })
  );
  expect(s.events).toContainEqual(
    expect.objectContaining({ node: "B2.01", event: "end", outcome: "ok" })
  );
});
it("agy_r6_t14_03_trace_join outgoing action and original receipt", async () => {
  const epoch = advancePairingEpoch();
  const trace = createTrace();
  const host = "PRIVATE-host";
  const sid = "PRIVATE-session";
  const headers: Headers[] = [];
  let id = "";
  vi.stubGlobal("fetch", async (_: string, init?: RequestInit) => {
    headers.push(new Headers(init?.headers));
    if (init?.body) id = JSON.parse(String(init.body)).actionId;
    return Response.json({
      hostId: host,
      sessionId: sid,
      actionId: id,
      state: init?.body ? "checking" : "applied",
    });
  });
  const { result } = renderHook(
    () =>
      useAction({
        host,
        sid,
        epoch,
        active: true,
        viewId: "PRIVATE-view",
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
  await act(async () => result.current.submit("PRIVATE-ticket", "PRIVATE-message"));
  await act(async () => result.current.check());
  expect(headers).toHaveLength(2);
  expect(result.current.state).toBe("applied");
  const raw = traceSummary(trace);
  expect(raw).not.toContain("PRIVATE");
  expect(raw).not.toContain(id);
  const events = JSON.parse(raw).events as { node: string; spanId: string; actionRef: string }[];
  for (const [index, node] of ["C1.02", "D1.03"].entries()) {
    const event = events.find((e) => e.node === node)!;
    expect(headers[index].get("X-Tuvis-Trace-Span")).toBe(event.spanId);
    expect(headers[index].get("X-Tuvis-Trace-Action")).toBe(event.actionRef);
  }
});
it("agy_r6_t14_03_trace_join preview stays scoped to card", async () => {
  const t = await setup("none");
  fireEvent.click(screen.getByTestId("file-panel-button"));
  await act(async () => {
    fireEvent.click(screen.getByRole("button", { name: /demo\.md/ }));
  });
  expect(t.files).toHaveLength(1);
  expect(t.files[0].get("X-Tuvis-Trace")).toBe(t.pages[0].get("X-Tuvis-Trace"));
  const copy = await t.copy();
  expect(copy.events).toContainEqual(
    expect.objectContaining({ node: "A4.04", event: "end", outcome: "ok" })
  );
});

it("agy_r6_t14_03_trace_join delayed old start cannot displace new query", () => {
  advancePairingEpoch();
  const trace = createTrace();
  const older = trace.attempt();
  const newer = trace.attempt().begin("B3.01");
  newer.end("blocked", "no_declaration");
  newer.context().skip("B3.02", "no_declaration");
  older.begin("B3.01").end("blocked", "offline");
  expect(JSON.parse(traceSummary(trace)).current).toMatchObject({
    attempt: 1,
    status: "not_requested",
    reason: "no_declaration",
  });
});
it("agy_r6_t14_03_trace_join late response after timeout is no longer missing", async () => {
  const t = await setup();
  await act(async () => {
    await vi.advanceTimersByTimeAsync(8001);
  });
  await act(async () => t.views[0].finish());
  const s = await t.copy();
  expect(s.current).toMatchObject({
    node: "B3.04",
    status: "discarded",
    reason: "request_timeout",
  });
  expect(
    s.events.filter(
      (e: { node: string; event: string }) => e.node === "B3.04" && e.event !== "begin"
    )
  ).toHaveLength(1);
});
it("agy_r6_t14_03_trace_join ancillary missing answer is not the control refusal", () => {
  advancePairingEpoch();
  const trace = createTrace();
  trace.skip("D2.02", "no_observation");
  const decision = trace.attempt().begin("B3.01");
  decision.end("blocked", "no_declaration");
  decision.context().skip("B3.02", "no_declaration");
  expect(JSON.parse(traceSummary(trace)).firstFailure).toBe("B3.01");
});

it.each(["match", "missing", "PRIVATE-malformed", "f".repeat(32)])(
  "trace14f1 valid view with echo %s",
  async (echo) => {
    const t = await setup(
      "A",
      {
        phase: "idle",
        sendState: "ready",
        reason: undefined,
        allowed: ["send"],
        binding: "s-PRIVATE-ticket",
        turn: "PRIVATE-turn",
        viewId: "PRIVATE-window",
        operationStatus: {
          send: {
            availability: "ready",
            reasonCode: "ready",
            recovery: "none",
            generationRef: "g",
          },
        },
      },
      echo
    );
    await act(async () => t.views[0].finish());
    fireEvent.change(screen.getByRole("textbox"), { target: { value: "PRIVATE-draft" } });
    expect(screen.getByRole("button", { name: "发送" })).toBeEnabled();
    const s = await t.copy();
    expect(JSON.stringify(s)).not.toContain("f".repeat(32));
    expect(s.current.status).toBe(echo === "match" ? "returned" : "gap");
    expect(s.current.link).toBe(echo === "match" ? "matched" : "unlinked");
  }
);
it.each([
  ["action_pending", "needs_check", "verify_action", "action_pending"],
  ["window_busy", "blocked", "wait", "window_busy"],
  ["dev_test_required", "blocked", "authorize", "device_unauthorized"],
  ["service_unreachable", "unknown", "recheck", "window_unverified"],
  ["config_incomplete", "blocked", "setup", "config_incomplete"],
])("trace14f1 captures refusal %s", async (reasonCode, availability, recovery, sendState) => {
  const t = await setup("A", {
    sendState,
    reason: reasonCode,
    operationStatus: { send: { availability, reasonCode, recovery, generationRef: "g" } },
  });
  await act(async () => t.views[0].finish());
  const s = await t.copy();
  const reason = reasonCode === "dev_test_required" ? "device_unauthorized" : reasonCode;
  expect(s.current).toMatchObject({ status: "blocked", reason });
  expect(s.events).toContainEqual(expect.objectContaining({ node: "B3.05", event: "end", reason }));
});
it("trace14f1 rejects unregistered codes and preserves the operation dictionary", () => {
  advancePairingEpoch();
  const source = readFileSync(
    resolve(__dirname, "../../src/mobile/antigravity/operationStatus.ts"),
    "utf8"
  );
  const codes = JSON.parse(
    source.match(/const reasons = (\[[\s\S]*?\]) as const/)![1].replace(/,\s*\]/, "]")
  ) as string[];
  const trace = createTrace();
  const expected = codes.filter((c) => !["ready", "dev_test_required"].includes(c));
  for (const code of [...expected, "PRIVATE-error"]) trace.begin("B3.04").end("blocked", code);
  const s = JSON.parse(traceSummary(trace));
  expect(
    s.events
      .filter((e: { event: string }) => e.event === "end")
      .map((e: { reason: string }) => e.reason)
  ).toEqual([...expected, null]);
});

it("trace14f1 stale unlinked refusal stays on its own card", async () => {
  const t = await setup("A", { sendState: "window_busy", reason: "window_busy" }, "PRIVATE-bad");
  await t.change("none");
  await act(async () => t.views[0].finish());
  const s = await t.copy();
  expect(s.current).toMatchObject({ status: "not_requested", reason: "no_declaration" });
  expect(s.queries).toContainEqual(
    expect.objectContaining({ status: "discarded", link: "unlinked", reason: "response_stale" })
  );
});
it("trace14f1 unlinked invalid response remains a failure", async () => {
  const t = await setup(
    "A",
    {
      operationStatus: {
        send: {
          availability: "unknown",
          reasonCode: "PRIVATE-unregistered",
          recovery: "recheck",
          generationRef: "g",
        },
      },
    },
    "missing"
  );
  await act(async () => t.views[0].finish());
  const s = await t.copy();
  expect(s.current).toMatchObject({
    status: "failed",
    link: "unlinked",
    reason: "invalid_response",
  });
});
