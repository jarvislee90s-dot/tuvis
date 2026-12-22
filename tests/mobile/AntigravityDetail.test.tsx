import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, afterAll, beforeAll, it, expect, vi } from "vitest";
import SessionDetail from "@/mobile/SessionDetail";
import type { Session } from "@/types/session";
import { pinZhNavigator } from "./pinZhNavigator";

let unpin: () => void;
beforeAll(async () => {
  unpin = await pinZhNavigator();
});
afterAll(() => unpin());
afterEach(() => {
  vi.useRealTimers();
  cleanup();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});
const url = "https://antigravity.google.com/r/A_b-12";
const session = {
  id: "sid",
  agentType: "antigravity",
  form: "app",
  status: "waiting",
  title: "Title",
  projectPath: "/tmp",
  lastMessage: "Summary",
  pid: 1,
} as Session;
function detail(overrides: Partial<Session> = {}) {
  return (
    <SessionDetail session={{ ...session, ...overrides }} onBack={() => {}} expectedHostId="host" />
  );
}
function response(extra = {}, hostId = "host") {
  return Response.json({
    hostId,
    antigravity: {
      sessionId: "sid",
      form: "app",
      reason: "recorded",
      pending: true,
      capabilities: { read: true },
      officialUrl: url,
      ...extra,
    },
    truncated: true,
    messages: [{ seq: 1, role: "assistant", kind: "assistant", content: "Transcript", ts: null }],
  });
}
function install() {
  const fetch = vi.fn(async (_input: string, _init?: RequestInit) => response());
  vi.stubGlobal("fetch", fetch);
  const blank = {
    opener: window as Window | null,
    document: document.implementation.createHTMLDocument(),
    close: vi.fn(),
  };
  const click = vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(() => {});
  const open = vi.spyOn(window, "open").mockReturnValue(blank as unknown as Window);
  return { fetch, open, blank, click };
}
it.each([
  ["tool_confirmation_pending", "等待审批"],
  ["stop_cancelled", "已取消"],
  ["stop_interrupted", "已中断"],
  ["stop_error", "运行失败"],
])("red status shows %s without enabling interaction", async (statusReason, label) => {
  install().fetch.mockResolvedValueOnce(
    response({ pending: statusReason === "tool_confirmation_pending" })
  );
  render(detail({ statusReason }));
  await screen.findByText("Transcript");
  expect(screen.getByText(label)).toBeVisible();
  expect(screen.queryByRole("textbox")).toBeNull();
  expect(document.querySelector('input[type="file"]')).toBeNull();
  if (statusReason.startsWith("stop_")) expect(screen.queryByText(/有待处理请求/)).toBeNull();
});

it("only reads guarded content, paginates and rechecks before opening", async () => {
  const { fetch, open, blank, click } = install();
  render(detail());
  await screen.findByText("Transcript");
  expect(screen.queryByRole("textbox")).toBeNull();
  expect(
    screen.getAllByRole("button").map((b) => b.textContent || b.getAttribute("aria-label"))
  ).toEqual(["返回", "打开官方实例", "加载更早消息", "复制: Transcript"]);
  expect(open).not.toHaveBeenCalled();
  fireEvent.click(screen.getByTestId("load-more"));
  await waitFor(() => expect(fetch.mock.calls[1][0]).toContain("limit=400"));
  fireEvent.click(screen.getByText("打开官方实例"));
  expect(open).toHaveBeenCalledWith("about:blank", "_blank");
  expect(blank.opener).toBeNull();
  await waitFor(() => expect(click).toHaveBeenCalledTimes(1));
  const link = blank.document.querySelector("a")!;
  expect(link.href).toBe(url);
  expect(link.rel).toBe("noopener noreferrer");
  expect(blank.close).not.toHaveBeenCalled();
  expect(fetch).toHaveBeenCalledTimes(3);
  fireEvent.focus(window);
  await waitFor(() => expect(fetch).toHaveBeenCalledTimes(4));
  for (const [path, init] of fetch.mock.calls) {
    expect(path).toMatch(/^\/m\/api\/v1\/session-messages\/guarded\?/);
    expect(path).toContain("expected_host_id=host");
    expect(init?.method ?? "GET").toBe("GET");
  }
});
it.each([403, 409])("drops stale content on %i", async (status) => {
  const { fetch, blank, click } = install();
  render(detail());
  await screen.findByText("Transcript");
  fetch.mockResolvedValueOnce(new Response(null, { status }));
  fireEvent.click(screen.getByText("打开官方实例"));
  await screen.findByText(/身份已失效/);
  expect(screen.queryByText("Transcript")).toBeNull();
  expect(click).not.toHaveBeenCalled();
  expect(blank.close).toHaveBeenCalled();
});
it.each([
  "https://antigravity.google.com/r/a?b",
  "https://a@antigravity.google.com/r/a",
  "https://antigravity.google.com.evil/r/a",
  "https://antigravity.google.com/r/a/b",
  "https://antigravity.google.com/r/a\n",
  "https://antigravity.google.com/r/" + "a".repeat(129),
])("rejects %s", async (officialUrl) => {
  install().fetch.mockResolvedValueOnce(response({ officialUrl }));
  render(detail());
  await screen.findByText("Transcript");
  expect(screen.queryByText("打开官方实例")).toBeNull();
});
it("keeps CLI summary and ignores late App responses", async () => {
  const { fetch } = install();
  let resolve!: (value: Response) => void;
  fetch
    .mockReturnValueOnce(
      new Promise((done) => {
        resolve = done;
      })
    )
    .mockResolvedValueOnce(response({ form: "cli", reason: "cli_unavailable" }));
  const view = render(detail());
  view.rerender(detail({ form: "cli" }));
  await screen.findByText(/CLI 目前/);
  expect(screen.getByText(/当前窗口可能不提供此入口/)).toBeInTheDocument();
  await act(async () => resolve(response()));
  expect(screen.getByText("Summary")).toBeInTheDocument();
  expect(screen.queryByText("Transcript")).toBeNull();
  expect(screen.getAllByRole("button")).toHaveLength(1);
});
it.each([
  [{ reason: "cli_unavailable", capabilities: { read: false }, pending: false }, "unverified"],
  [{ reason: "recorded", pending: true }, "pending"],
  [{ reason: "recorded", pending: false }, "noCapability"],
  [{ reason: "no_transcript", pending: false }, "noTranscript"],
] as const)(
  "explains missing CLI send using the current verified page (%s)",
  async (meta, reason) => {
    const { fetch } = install();
    fetch.mockResolvedValueOnce(response({ form: "cli", ...meta }));
    render(detail({ form: "cli", status: "idle" }));
    await waitFor(() =>
      expect(screen.getByTestId("agy-send-unavailable")).toHaveAttribute("data-reason", reason)
    );
    expect(!!screen.queryByText("Transcript")).toBe(meta.reason === "recorded");
    expect(screen.queryByRole("textbox")).toBeNull();
    expect(screen.queryByRole("button", { name: "发送" })).toBeNull();
    expect(fetch.mock.calls.every(([, init]) => (init?.method ?? "GET") === "GET")).toBe(true);
  }
);

it("does not use a different target's CLI pending state as the send explanation", async () => {
  install().fetch.mockResolvedValueOnce(
    response({ form: "cli", sessionId: "other", pending: true })
  );
  render(detail({ form: "cli", status: "idle" }));
  await waitFor(() =>
    expect(screen.getByTestId("agy-send-unavailable")).toHaveAttribute("data-reason", "unverified")
  );
  expect(screen.queryByRole("textbox")).toBeNull();
  expect(screen.queryByText("Transcript")).toBeNull();
});

it("reports a verified busy control state without enabling the CLI composer", async () => {
  const { fetch } = install();
  const declaration = {
    hostId: "host",
    sessionId: "sid",
    form: "cli",
    phase: "unknown",
    allowed: [],
    reason: "antigravity_read_only",
  };
  fetch
    .mockResolvedValueOnce(response({ form: "cli", pending: false, control: declaration }))
    .mockResolvedValueOnce(Response.json({ ...declaration, phase: "busy" }));
  render(detail({ form: "cli", status: "processing" }));
  await waitFor(() =>
    expect(screen.getByTestId("agy-send-unavailable")).toHaveAttribute("data-reason", "busy")
  );
  expect(screen.getByTestId("agy-send-unavailable")).toHaveTextContent("请等待当前回合结束");
  expect(screen.getByText("Transcript")).toBeVisible();
  expect(screen.queryByRole("textbox")).toBeNull();
  expect(fetch.mock.calls.every(([, init]) => (init?.method ?? "GET") === "GET")).toBe(true);
});

it("shows verified project and activity when no transcript is available", async () => {
  install().fetch.mockResolvedValueOnce(response({ reason: "no_transcript", pending: false }));
  render(
    detail({ projectName: "Demo 1", lastActivityAt: "2026-12-19T06:14:00Z", lastMessage: null })
  );
  await screen.findByText(/未找到此会话的正文/);
  expect(screen.getByText("Demo 1")).toBeInTheDocument();
  expect(screen.getByText("最近活动")).toBeInTheDocument();
  expect(screen.queryByText("Transcript")).toBeNull();
  expect(screen.queryByRole("textbox")).toBeNull();
});
it.each([
  [{ sessionId: "other" }, "host"],
  [{}, "other"],
] as const)("rejects identity mismatch %s %s", async (extra, host) => {
  install().fetch.mockResolvedValueOnce(response(extra, host));
  render(detail());
  await screen.findByText(/身份已失效/);
  expect(screen.queryByText("Transcript")).toBeNull();
});
it("reports unknown instance without links or transcript", async () => {
  install().fetch.mockResolvedValueOnce(response({ reason: "ambiguous_instance" }));
  render(detail());
  await screen.findByText(/无法确认原实例/);
  expect(screen.queryByText("Transcript")).toBeNull();
  expect(screen.queryByText("打开官方实例")).toBeNull();
});
it("does not follow a replacement target on click", async () => {
  const { fetch, blank, click } = install();
  render(detail());
  await screen.findByText("Transcript");
  fetch.mockResolvedValueOnce(response({ officialUrl: url + "2", reason: "no_transcript" }));
  fireEvent.click(screen.getByText("打开官方实例"));
  await screen.findByText(/未找到此会话/);
  expect(screen.queryByText("Transcript")).toBeNull();
  expect(click).not.toHaveBeenCalled();
  expect(blank.close).toHaveBeenCalled();
});
it("opens a document with the confirmed host and closes it on revocation", async () => {
  const { fetch } = install();
  const page = await response().json();
  page.messages[0].content = "[Report](report.md)";
  fetch
    .mockResolvedValueOnce(Response.json(page))
    .mockResolvedValueOnce(
      new Response("file preview", { headers: { "Content-Type": "text/plain" } })
    )
    .mockResolvedValueOnce(new Response(null, { status: 403 }));
  render(detail());
  fireEvent.click(await screen.findByText("Report"));
  await waitFor(() => expect(fetch.mock.calls[1][0]).toContain("/file?"));
  expect(fetch.mock.calls[1][0]).toContain("expected_host_id=host");
  expect(fetch.mock.calls[1][0]).toContain("agent_type=antigravity");
  fireEvent.focus(window);
  await screen.findByText(/身份已失效/);
  expect(screen.queryByText("Report")).toBeNull();
});
it("handles popup blocking without navigating", async () => {
  const { open, click } = install();
  open.mockReturnValue(null);
  render(detail());
  fireEvent.click(await screen.findByText("打开官方实例"));
  expect(screen.getByRole("alert")).toHaveTextContent("拦截");
  expect(click).not.toHaveBeenCalled();
});
it("opens a file listed in the guarded page", async () => {
  const { fetch } = install();
  const body = await response().json();
  body.files = [{ path: "/tmp/result.md" }];
  fetch
    .mockResolvedValueOnce(Response.json(body))
    .mockResolvedValueOnce(Response.json({ content: "preview", mime: "text/markdown", size: 7 }));
  render(detail());
  fireEvent.click(await screen.findByText(/文件面板/));
  fireEvent.click(screen.getByText("/tmp/result.md"));
  await waitFor(() => expect(fetch.mock.calls[1][0]).toContain("/file?"));
  const query = new URL(fetch.mock.calls[1][0], location.origin).searchParams;
  expect(Object.fromEntries(query)).toMatchObject({
    session_id: "sid",
    agent_type: "antigravity",
    expected_host_id: "host",
    path: "/tmp/result.md",
  });
  expect(await screen.findByText("preview")).toBeVisible();
  fetch.mockResolvedValueOnce(new Response(null, { status: 409 }));
  fireEvent.focus(window);
  await screen.findByText(/身份已失效/);
  expect(screen.queryByText("preview")).toBeNull();
  expect(screen.queryByText("Transcript")).toBeNull();
  expect(screen.queryByText("打开官方实例")).toBeNull();
});
it.each(["app", "cli"] as const)(
  "stops %s pagination at 1000 and preserves the expanded step",
  async (form) => {
    const { fetch } = install();
    const body = await response({ form }).json();
    body.messages[0].kind = "thinking";
    fetch.mockImplementation(async () => Response.json(body));
    render(detail({ form }));
    const step = await screen.findByTestId("msg-1");
    const summary = step.querySelector("summary")!;
    fireEvent.click(summary);
    for (let limit = 400; limit <= 1000; limit += 200) {
      fireEvent.click(screen.getByTestId("load-more"));
      await waitFor(() => expect(fetch.mock.calls[limit / 200 - 1][0]).toContain("limit=" + limit));
    }
    expect(screen.getByText(/1000 条/)).toBeInTheDocument();
    expect(screen.queryByTestId("load-more")).toBeNull();
    expect(screen.getByTestId("msg-1").querySelector("details")?.open).toBe(true);
  }
);
it("lets an 11s read finish before scheduling another and aborts a stalled refresh", async () => {
  vi.useFakeTimers();
  const { fetch } = install();
  fetch
    .mockImplementationOnce(
      () => new Promise((resolve) => setTimeout(() => resolve(response()), 11000))
    )
    .mockImplementationOnce(() => new Promise(() => {}));
  render(detail());
  await act(() => vi.advanceTimersByTimeAsync(10000));
  fireEvent.focus(window);
  expect(fetch).toHaveBeenCalledTimes(1);
  await act(() => vi.advanceTimersByTimeAsync(1000));
  expect(screen.getByText("Transcript")).toBeInTheDocument();
  await act(() => vi.advanceTimersByTimeAsync(10000));
  expect(fetch).toHaveBeenCalledTimes(2);
  await act(() => vi.advanceTimersByTimeAsync(30000));
  expect(fetch.mock.calls[1][1]?.signal?.aborted).toBe(true);
  expect(screen.queryByText("Transcript")).toBeNull();
  expect(screen.queryByText("打开官方实例")).toBeNull();
  expect(screen.getByText(/无法读取正文/)).toBeInTheDocument();
});
it.each([403, 409])("a late %i during official revalidation cancels navigation", async (status) => {
  const { fetch, blank, click } = install();
  render(detail());
  await screen.findByText("Transcript");
  let release!: (r: Response) => void;
  fetch
    .mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          release = resolve;
        })
    )
    .mockImplementationOnce(() => new Promise(() => {}));
  fireEvent.focus(window);
  fireEvent.click(screen.getByText("打开官方实例"));
  expect(fetch.mock.calls[1][1]?.signal?.aborted).toBe(true);
  await act(async () => release(new Response(null, { status })));
  expect(blank.close).toHaveBeenCalled();
  expect(click).not.toHaveBeenCalled();
  expect(screen.queryByText("Transcript")).toBeNull();
  expect(screen.queryByText("打开官方实例")).toBeNull();
  expect(fetch.mock.calls[2][1]?.signal?.aborted).toBe(true);
});
it("clears the page and cancels an outstanding popup when offline or detached", async () => {
  const { fetch, blank } = install();
  const view = render(detail());
  await screen.findByText("Transcript");
  fetch.mockImplementationOnce(() => new Promise(() => {}));
  fireEvent.click(screen.getByText("打开官方实例"));
  fireEvent(window, new Event("offline"));
  expect(blank.close).toHaveBeenCalled();
  expect(screen.queryByText("Transcript")).toBeNull();
  expect(screen.queryByText("打开官方实例")).toBeNull();
  fireEvent(window, new Event("online"));
  await screen.findByText("Transcript");
  view.rerender(
    <SessionDetail session={session} windowDetached expectedHostId="host" onBack={() => {}} />
  );
  expect(screen.queryByText("Transcript")).toBeNull();
  expect(screen.queryByText("打开官方实例")).toBeNull();
  expect(screen.getByText(/身份已失效/)).toBeInTheDocument();
});
it("starts at the latest message and keeps the anchor while paging and polling", async () => {
  const { fetch } = install();
  const page = await response().json();
  page.messages.unshift({ ...page.messages[0], seq: 0, content: "Earlier" });
  fetch
    .mockImplementationOnce(async () => response())
    .mockImplementation(async () => Response.json(page));
  render(detail());
  const area = screen.getByTestId("message-area");
  Object.defineProperties(area, {
    scrollHeight: { get: () => area.querySelectorAll("article").length * 1000 },
    clientHeight: { value: 300 },
  });
  await screen.findByText("Transcript");
  expect(area.scrollTop).toBe(1000);
  area.scrollTop = 40;
  const msg = screen.getByTestId("msg-1");
  vi.spyOn(msg, "getBoundingClientRect").mockImplementation(
    () =>
      new DOMRect(
        0,
        (area.querySelectorAll("article").length - 1) * 1000 - area.scrollTop,
        300,
        1000
      )
  );
  fireEvent.click(screen.getByTestId("load-more"));
  await screen.findByText("Earlier");
  expect(area.scrollTop).toBe(1040);
  area.scrollTop = 1200;
  await act(async () => {
    fireEvent.focus(window);
  });
  expect(area.scrollTop).toBe(1200);
});

it("reads verified CLI content without an App link", async () => {
  install().fetch.mockResolvedValueOnce(response({ form: "cli" }));
  render(detail({ form: "cli" }));
  expect(await screen.findByText("Transcript")).toBeVisible();
  expect(screen.queryByText("打开官方实例")).toBeNull();
});

it.each([403, 409])("clears CLI content when preview fails with %i", async (status) => {
  const { fetch } = install();
  const body = await response({ form: "cli" }).json();
  body.files = [{ path: "/tmp/result.md" }];
  fetch
    .mockResolvedValueOnce(Response.json(body))
    .mockResolvedValueOnce(new Response(null, { status }));
  render(detail({ form: "cli" }));
  fireEvent.click(await screen.findByText(/文件面板/));
  fireEvent.click(screen.getByText("/tmp/result.md"));
  await screen.findByText(/身份已失效/);
  expect(screen.queryByText("Transcript")).toBeNull();
});

it.each(["page", "preview"])(
  "discards delayed CLI %s on host changes and reopens the same path",
  async (operation) => {
    const { fetch } = install();
    const body = await response({ form: "cli" }).json();
    body.files = [{ path: "/tmp/result.md" }];
    let resolve!: (value: Response) => void;
    fetch
      .mockResolvedValueOnce(Response.json(body))
      .mockReturnValueOnce(
        new Promise((done) => {
          resolve = done;
        })
      )
      .mockResolvedValueOnce(
        Response.json({
          ...body,
          hostId: "second",
          messages: [{ ...body.messages[0], content: "Second" }],
        })
      )
      .mockResolvedValueOnce(
        Response.json({ content: "Fresh file", mime: "text/markdown", size: 10 })
      );
    const cli = (host: string) => (
      <SessionDetail
        session={{ ...session, form: "cli" }}
        expectedHostId={host}
        onBack={() => {}}
      />
    );
    const openFile = async () => {
      fireEvent.click(await screen.findByText(/文件面板/));
      fireEvent.click(screen.getByText("/tmp/result.md"));
    };
    const view = render(cli("host"));
    await screen.findByText("Transcript");
    if (operation === "page") fireEvent.click(screen.getByTestId("load-more"));
    else await openFile();
    await waitFor(() => expect(fetch).toHaveBeenCalledTimes(2));
    view.rerender(cli("second"));
    expect(screen.queryByText("Transcript")).toBeNull();
    await screen.findByText("Second");
    await openFile();
    await screen.findByText("Fresh file");
    await act(async () =>
      resolve(
        operation === "page"
          ? Response.json(body)
          : Response.json({ content: "Old file", mime: "text/markdown", size: 8 })
      )
    );
    expect(screen.queryByText("Old file")).toBeNull();
    expect(screen.queryByText("Transcript")).toBeNull();
    expect(screen.getByText("Fresh file")).toBeVisible();
    expect(fetch.mock.calls[3][0]).toContain("expected_host_id=second");
  }
);

it("recovers CLI content only after the original window is verified again", async () => {
  vi.useFakeTimers();
  const { fetch } = install();
  fetch
    .mockResolvedValueOnce(response({ form: "cli" }))
    .mockResolvedValueOnce(new Response(null, { status: 409 }))
    .mockResolvedValueOnce(
      response({ form: "cli", reason: "cli_unavailable", capabilities: { read: false } })
    )
    .mockResolvedValueOnce(response({ form: "cli" }));
  render(detail({ form: "cli" }));
  await act(() => vi.advanceTimersByTimeAsync(0));
  expect(screen.getByText("Transcript")).toBeVisible();
  await act(() => vi.advanceTimersByTimeAsync(10000));
  expect(screen.queryByText("Transcript")).toBeNull();
  await act(() => vi.advanceTimersByTimeAsync(10000));
  expect(screen.getByText("Summary")).toBeVisible();
  expect(screen.queryByText("Transcript")).toBeNull();
  await act(() => vi.advanceTimersByTimeAsync(10000));
  expect(screen.getByText("Transcript")).toBeVisible();
});

async function openPreviewFailure(form: "cli" | "app", failure: Response) {
  const { fetch } = install();
  const body = await response({ form }).json();
  body.files = [{ path: "/tmp/result.md" }];
  fetch.mockResolvedValueOnce(Response.json(body)).mockResolvedValueOnce(failure);
  render(detail({ form }));
  fireEvent.click(await screen.findByText(/文件面板/));
  fireEvent.click(screen.getByText("/tmp/result.md"));
  return fetch;
}

it.each(["app", "cli"] as const)("keeps %s content for known file errors", async (form) => {
  for (const [failure, message] of [
    [Response.json({ error: "not_found" }, { status: 403 }), "文件不存在"],
    [Response.json({ error: "too_large" }, { status: 403 }), "20 MiB"],
    [Response.json({ error: "permission_denied" }, { status: 403 }), "无权限读取"],
    [new Response("broken", { headers: { "Content-Type": "image/png" } }), "图片尺寸"],
  ] as const) {
    await openPreviewFailure(form, failure);
    expect(await screen.findByTestId("preview-error")).toHaveTextContent(message);
    expect(screen.getByText("Transcript")).toBeInTheDocument();
    expect(!!screen.queryByText("打开官方实例")).toBe(form === "app");
    cleanup();
  }
});

it.each(["app", "cli"] as const)(
  "drops %s content for unrecognized or identity 403",
  async (form) => {
    for (const error of ["unknown", "host_changed"]) {
      await openPreviewFailure(form, Response.json({ error }, { status: 403 }));
      await screen.findByText(/身份已失效/);
      expect(screen.queryByText("Transcript")).toBeNull();
      expect(screen.queryByText("打开官方实例")).toBeNull();
      cleanup();
    }
  }
);

it("rechecks CLI content after preview 409 without restoring preview", async () => {
  vi.useFakeTimers();
  const { fetch } = install();
  const body = await response({ form: "cli" }).json();
  body.files = [{ path: "/tmp/result.md" }];
  fetch
    .mockResolvedValueOnce(Response.json(body))
    .mockResolvedValueOnce(new Response(null, { status: 409 }))
    .mockResolvedValueOnce(Response.json(body));
  render(detail({ form: "cli" }));
  await act(() => vi.advanceTimersByTimeAsync(0));
  fireEvent.click(screen.getByText(/文件面板/));
  fireEvent.click(screen.getByText("/tmp/result.md"));
  await act(() => vi.advanceTimersByTimeAsync(0));
  expect(screen.getByText(/身份已失效/)).toBeVisible();
  await act(() => vi.advanceTimersByTimeAsync(10000));
  expect(fetch).toHaveBeenCalledTimes(3);
  expect(fetch.mock.calls[2][0]).toContain("session-messages");
  expect(screen.getByText("Transcript")).toBeVisible();
});

it.each([undefined, url + "?p=c%2Fsid", "https://example.org/"])(
  "keeps CLI handoff manual even with a server-provided link %s",
  async (cliOfficialUrl) => {
    const { fetch, open } = install();
    fetch.mockImplementation(async () => response({ form: "cli", cliOfficialUrl }));
    render(detail({ form: "cli" }));
    await screen.findByText("Transcript");
    expect(screen.getByText(/当前窗口可能不提供此入口/)).toBeVisible();
    expect(screen.queryByText(/打开官方实例|打开此对话/)).toBeNull();
    expect(screen.queryByRole("link")).toBeNull();
    fireEvent.focus(window);
    await waitFor(() => expect(fetch).toHaveBeenCalledTimes(2));
    expect(fetch.mock.calls.every(([, init]) => (init?.method ?? "GET") === "GET")).toBe(true);
    expect(open).not.toHaveBeenCalled();
  }
);

it.each([{}, { binding: "forged" }, { hostId: "wrong" }, { allowed: ["send"] }, { reason: "old" }])(
  "agy_p4_t15 requires an exact CLI discovery declaration %j",
  async (overrides) => {
    const { fetch } = install();
    const control = {
      hostId: "host",
      sessionId: "sid",
      form: "cli",
      phase: "unknown",
      allowed: [],
      reason: "antigravity_read_only",
      ...overrides,
    };
    fetch.mockResolvedValueOnce(
      response({
        form: "cli",
        pending: false,
        control: Object.keys(overrides).length ? control : undefined,
      })
    );
    render(detail({ form: "cli", status: "idle" }));
    await screen.findByText("Transcript");
    expect(fetch).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole("textbox")).toBeNull();
  }
);

it("agy_p4_t15 waits for a fresh binding after delivery before sending the next draft", async () => {
  const { fetch } = install();
  const control = {
    hostId: "host",
    sessionId: "sid",
    form: "cli",
    phase: "unknown",
    allowed: [],
    reason: "antigravity_read_only",
  };
  const body = () => response({ form: "cli", pending: false, control });
  const writable = (binding: string) =>
    Response.json({
      ...control,
      viewId: "stable",
      reason: undefined,
      phase: "idle",
      allowed: ["send"],
      binding,
    });
  let release!: () => void;
  const bindings: string[] = [];
  const send = async (_path: string, init?: RequestInit) => {
    const req = JSON.parse(String(init?.body));
    bindings.push(req.binding);
    return Response.json({
      hostId: "host",
      sessionId: "sid",
      actionId: req.actionId,
      state: "applied",
    });
  };
  fetch
    .mockResolvedValueOnce(body())
    .mockResolvedValueOnce(writable("first"))
    .mockImplementationOnce(send)
    .mockResolvedValueOnce(body())
    .mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          release = () => resolve(writable("second"));
        })
    )
    .mockImplementationOnce(send)
    .mockResolvedValueOnce(body())
    .mockResolvedValueOnce(Response.json(control));
  render(detail({ form: "cli", status: "idle" }));
  const box = await screen.findByRole("textbox");
  fireEvent.change(box, { target: { value: "first" } });
  fireEvent.click(screen.getByRole("button", { name: "发送" }));
  fireEvent.change(box, { target: { value: "second" } });
  await waitFor(() => expect(fetch).toHaveBeenCalledTimes(5));
  expect(screen.queryByRole("button", { name: "发送" })).toBeNull();
  await act(async () => release());
  fireEvent.click(await screen.findByRole("button", { name: "发送" }));
  await waitFor(() => expect(fetch).toHaveBeenCalledTimes(8));
  expect(bindings).toEqual(["first", "second"]);
});

it("agy_p4_t22 keeps app draft and sends zero POST when opening official page", async () => {
  const { fetch, open, blank, click } = install();
  fetch.mockImplementation(async (path: string) => {
    if (path.includes("/session-messages"))
      return response({
        pending: false,
        control: {
          hostId: "host",
          sessionId: "sid",
          form: "app",
          phase: "unknown",
          allowed: [],
          reason: "antigravity_read_only",
        },
      });
    if (path.includes("/antigravity/view?"))
      return Response.json({
        viewId: "app-v1",
        hostId: "host",
        sessionId: "sid",
        form: "app",
        binding: "ab1",
        phase: "idle",
        allowed: ["send"],
      });
    throw Error("unexpected: " + path);
  });
  render(detail({ status: "idle" }));
  const box = await screen.findByRole("textbox");
  fireEvent.change(box, { target: { value: "unsent official handoff draft" } });
  fireEvent.click(screen.getByText("打开官方实例"));
  expect(open).toHaveBeenCalledWith("about:blank", "_blank");
  expect(blank.opener).toBeNull();
  await waitFor(() => expect(click).toHaveBeenCalledTimes(1));
  expect(screen.getByRole("textbox")).toHaveValue("unsent official handoff draft");
  fireEvent.focus(window);
  await waitFor(() =>
    expect(
      fetch.mock.calls.filter(([p]) => p.includes("/session-messages")).length
    ).toBeGreaterThanOrEqual(3)
  );
  expect(fetch.mock.calls.filter(([, init]) => (init?.method ?? "GET") === "POST")).toHaveLength(0);
  expect(screen.getByRole("textbox")).toHaveValue("unsent official handoff draft");
});

it("agy_p4_t30_copy distinguishes unknown outcomes from accepted and not sent in both languages", async () => {
  const en = (await import("@/i18n/locales/en.json")).default.mobile.antigravity;
  const zh = (await import("@/i18n/locales/zh.json")).default.mobile.antigravity;
  expect.soft(en.delivery).toMatchObject({
    accepted: "Accepted, delivery not yet confirmed",
    notSent: "Confirmed not sent",
    unknown: "Delivery unknown. Check the original message. Do not resend.",
  });
  expect.soft(en.pendingCard.state).toMatchObject({
    accepted: "Accepted, awaiting confirmation",
    notSent: "Confirmed not applied",
    unknown: "Result unknown. Check the original action. Do not resubmit.",
  });
  expect(zh.delivery).toMatchObject({
    accepted: "已受理，尚未确认送达",
    notSent: "已确认未发送",
    unknown: "结果未知，请核对送达情况，勿重复发送。",
  });
  expect(zh.pendingCard.state).toMatchObject({
    accepted: "已受理，等待确认",
    notSent: "已确认未执行",
    unknown: "结果未知，请核对结果，勿重复提交",
  });
});
