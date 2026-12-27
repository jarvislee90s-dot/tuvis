import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, afterAll, beforeAll, it, expect, vi } from "vitest";
import SessionDetail from "@/mobile/SessionDetail";
import type { Session } from "@/types/session";
import { pinZhNavigator } from "./pinZhNavigator";
import { prefix as markerPrefix, remember, recall } from "@/mobile/antigravity/markers";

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
async function openListedFile(path = "/tmp/result.md") {
  const entry =
    screen.queryByTestId("file-panel-button") ?? (await screen.findByTestId("file-panel-button"));
  fireEvent.click(entry);
  const name = path.split("/").pop()!;
  const matcher = new RegExp(name.replace(/\./g, "\\."));
  fireEvent.click(
    screen.queryByRole("button", { name: matcher }) ??
      (await screen.findByRole("button", { name: matcher }))
  );
}
function install(officialLookup?: (input: string, init?: RequestInit) => Promise<Response>) {
  // FilePanel 挂载时会读取 /channel（纯装饰）；由全局包装直接应答，不经过测试 spy，
  // 因此不占用按顺序排队的响应，也不计入 fetch.mock.calls 的顺序索引。
  const fetch = vi.fn(async (_input: string, _init?: RequestInit) => response());
  vi.stubGlobal("fetch", (input: string, init?: RequestInit) =>
    String(input).includes("/channel")
      ? Promise.resolve(Response.json({ via: "lan", limited: false }))
      : String(input).includes("/antigravity/official")
        ? (officialLookup?.(input, init) ??
          Promise.resolve(Response.json({ hostId: "host", officialUrl: url })))
        : fetch(input, init)
  );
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
  ).toEqual(["返回", "文件面板", "打开官方实例", "加载更早消息", "复制: Transcript"]);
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
  // R3 Task 23：无实际入口的 CLI 官方远控长期占位提示已删除。
  expect(screen.queryByText(/当前窗口可能不提供此入口/)).toBeNull();
  await act(async () => resolve(response()));
  expect(screen.getByText("Summary")).toBeInTheDocument();
  expect(screen.queryByText("Transcript")).toBeNull();
  expect(screen.getAllByRole("button").map((b) => b.getAttribute("aria-label"))).toEqual([
    "返回",
    "文件面板",
  ]);
  const details = screen.getByTestId("agy-trace");
  expect(details).not.toHaveAttribute("open");
  fireEvent.click(screen.getByText("诊断详情"));
  expect(screen.getByRole("button", { name: /^复制脱敏诊断摘要: [a-f0-9]{8}$/ })).toBeVisible();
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
    if (meta.reason === "recorded") {
      expect(screen.getByRole("textbox", { name: "消息草稿" })).toBeEnabled();
      expect(screen.getByRole("button", { name: "发送" })).toBeDisabled();
    } else {
      expect(screen.queryByRole("textbox")).toBeNull();
      expect(screen.queryByRole("button", { name: "发送" })).toBeNull();
    }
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
  expect(screen.getByRole("textbox", { name: "消息草稿" })).toBeEnabled();
  expect(screen.getByRole("button", { name: "发送" })).toBeDisabled();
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
it("reports unknown instance without transcript but keeps the host-level official link", async () => {
  install().fetch.mockResolvedValueOnce(response({ reason: "ambiguous_instance" }));
  render(detail());
  await screen.findByText(/无法确认原实例/);
  expect(screen.queryByText("Transcript")).toBeNull();
  // R3 Task 22：实例歧义不影响已保存的 App 官方网页入口。
  expect(screen.getByText("打开官方实例")).toBeVisible();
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
  await openListedFile();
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
  // 身份失效后，等主机级独立读取成功再展示入口。
  expect(await screen.findByText("打开官方实例")).toBeVisible();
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
  expect(screen.getByText(/无法读取正文/)).toBeInTheDocument();
  // R3 Task 22：读取失败不清除主机级 App 官方入口。
  expect(screen.getByText("打开官方实例")).toBeVisible();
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
  // 身份失效后仍保留主机级 App 官方入口（Task 22）。
  expect(screen.getByText("打开官方实例")).toBeVisible();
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
  // R3 Task 22：离线/窗口退出后主机级 App 官方入口仍保留。
  await waitFor(() => expect(screen.getByText("打开官方实例")).toBeVisible());
  fireEvent(window, new Event("online"));
  await screen.findByText("Transcript");
  view.rerender(
    <SessionDetail session={session} windowDetached expectedHostId="host" onBack={() => {}} />
  );
  expect(screen.queryByText("Transcript")).toBeNull();
  expect(screen.getByText("打开官方实例")).toBeVisible();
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
  await openListedFile();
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
      await openListedFile();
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
  await openListedFile();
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
      // 仅 App 等待主机级入口独立核验，CLI 仍不允许出现。
      if (form === "app") expect(await screen.findByText("打开官方实例")).toBeVisible();
      else expect(screen.queryByText("打开官方实例")).toBeNull();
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
  await openListedFile();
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
    // R3 Task 23：CLI 不展示无实际入口的官方远控占位提示。
    expect(screen.queryByText(/当前窗口可能不提供此入口/)).toBeNull();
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
    expect(screen.getByRole("textbox", { name: "消息草稿" })).toBeEnabled();
    expect(screen.getByRole("button", { name: "发送" })).toBeDisabled();
  }
);

it("agy_r3 host-level official link opens on a detached App page via /antigravity/official", async () => {
  const { fetch, blank, click } = install();
  const officialPaths: string[] = [];
  vi.stubGlobal("fetch", (input: string, init?: RequestInit) => {
    if (String(input).includes("/antigravity/official")) {
      officialPaths.push(String(input));
      return Promise.resolve(Response.json({ hostId: "host", officialUrl: url }));
    }
    if (String(input).includes("/channel"))
      return Promise.resolve(Response.json({ via: "lan", limited: false }));
    return fetch(input, init);
  });
  const view = render(detail());
  await screen.findByText("Transcript");
  view.rerender(
    <SessionDetail session={session} windowDetached expectedHostId="host" onBack={() => {}} />
  );
  const button = await screen.findByText("打开官方实例");
  click.mockClear();
  officialPaths.length = 0;
  fireEvent.click(button);
  await waitFor(() => expect(officialPaths.length).toBeGreaterThan(0));
  await waitFor(() => expect(click).toHaveBeenCalled());
  expect(blank.close).not.toHaveBeenCalled();
  expect(blank.document.querySelector("a")?.getAttribute("href")).toBe(url);
});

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
  await waitFor(() => expect(screen.queryByTestId("agy-send-unavailable")).toBeNull());
  const box = screen.getByRole("textbox");
  fireEvent.change(box, { target: { value: "first" } });
  fireEvent.click(screen.getByRole("button", { name: "发送" }));
  fireEvent.change(box, { target: { value: "second" } });
  await waitFor(() => expect(fetch).toHaveBeenCalledTimes(5));
  expect(screen.getByRole("button", { name: "发送" })).toBeDisabled();
  await act(async () => release());
  fireEvent.click(await screen.findByRole("button", { name: "发送" }));
  await waitFor(() => expect(fetch).toHaveBeenCalledTimes(8));
  expect(bindings).toEqual(["first", "second"]);
});

it("agy_p4_t22 App stays read-only with a legacy reply grant before and after official navigation", async () => {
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
  await screen.findByText("Transcript");
  expect(screen.queryByRole("textbox")).toBeNull();
  fireEvent.click(screen.getByText("打开官方实例"));
  expect(open).toHaveBeenCalledWith("about:blank", "_blank");
  expect(blank.opener).toBeNull();
  await waitFor(() => expect(click).toHaveBeenCalledTimes(1));
  expect(screen.queryByRole("textbox")).toBeNull();
  fireEvent.focus(window);
  await waitFor(() =>
    expect(
      fetch.mock.calls.filter(([p]) => p.includes("/session-messages")).length
    ).toBeGreaterThanOrEqual(3)
  );
  expect(fetch.mock.calls.filter(([, init]) => (init?.method ?? "GET") === "POST")).toHaveLength(0);
  expect(screen.queryByRole("textbox")).toBeNull();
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

it("agy_r2 uses the generic file panel when the App page carries file information", async () => {
  const { fetch } = install();
  const body = await response().json();
  body.files = [
    {
      path: "/tmp/result.md",
      lastSeq: 1,
      lastTs: null,
      hits: 1,
      modified: false,
      origin: "tool_read",
    },
  ];
  fetch.mockImplementation(async (path: string) => {
    if (path.includes("/session-messages")) return Response.json(body);
    if (path.includes("/file?"))
      return Response.json({ content: "preview", mime: "text/markdown", size: 7 });
    return Response.json({});
  });
  render(detail());
  await screen.findByText("Transcript");
  const entry =
    screen.queryByTestId("file-panel-button") ??
    screen.queryByRole("button", { name: /文件面板|file panel/i });
  expect(entry, "generic file panel entry button must exist").not.toBeNull();
  fireEvent.click(entry!);
  expect(screen.getByTestId("file-panel")).toBeInTheDocument();
  expect(screen.getByTestId("file-scope-select")).toBeInTheDocument();
  expect(screen.getByTestId("file-origin-select")).toBeInTheDocument();
  expect(screen.getByTestId("file-kind-select")).toBeInTheDocument();
  const row = screen.getByRole("button", { name: /result\.md/ });
  expect(row).toBeVisible();
  fireEvent.click(row);
  await waitFor(() =>
    expect(fetch.mock.calls.some(([path]) => String(path).includes("/file?"))).toBe(true)
  );
});

it("agy_r2_t06_same_filename_in_two_sessions_shows_own_content_without_cross_display", async () => {
  // 同项目两个会话使用同名不同内容的文件，分别打开后内容正确，交叉显示次数为零。
  const bySession: Record<string, { content: string }> = {
    sid: { content: "content-of-session-A" },
    "sid-2": { content: "content-of-session-B" },
  };
  const bodies: Record<string, unknown> = {};
  for (const id of Object.keys(bySession)) {
    bodies[id] = {
      hostId: "host",
      antigravity: {
        sessionId: id,
        form: id === "sid" ? "app" : "cli",
        reason: "recorded",
        pending: false,
        capabilities: { read: true },
      },
      truncated: false,
      messages: [
        { seq: 1, role: "assistant", kind: "assistant", content: `Transcript-${id}`, ts: null },
      ],
      files: [
        {
          path: "/project/shared.md",
          lastSeq: 1,
          lastTs: null,
          hits: 1,
          modified: false,
          origin: "tool_write",
        },
      ],
    };
  }
  const fetch = vi.fn(async (path: string) => {
    if (path.includes("/channel")) return Response.json({ via: "lan", limited: false });
    const sid = new URL(path, "http://x").searchParams.get("session_id");
    if (path.includes("/session-messages")) return Response.json(bodies[sid ?? "sid"]);
    if (path.includes("/file?")) {
      const fileSid = new URL(path, "http://x").searchParams.get("session_id") ?? "sid";
      return Response.json({
        content: bySession[fileSid].content,
        mime: "text/markdown",
        size: 10,
      });
    }
    return Response.json({});
  });
  vi.stubGlobal("fetch", fetch);
  const view = render(detail());
  await screen.findByText("Transcript-sid");
  fireEvent.click(screen.getByTestId("file-panel-button"));
  fireEvent.click(await screen.findByRole("button", { name: /shared\.md/ }));
  await screen.findByText("content-of-session-A");
  expect(screen.queryByText("content-of-session-B")).toBeNull();
  // 切到另一个会话（同文件名）：只显示自己的内容，不残留上一会话。
  view.rerender(detail({ id: "sid-2", form: "cli" }));
  await screen.findByText("Transcript-sid-2");
  expect(screen.queryByText("content-of-session-A")).toBeNull();
  fireEvent.click(screen.getByTestId("file-panel-button"));
  fireEvent.click(await screen.findByRole("button", { name: /shared\.md/ }));
  await screen.findByText("content-of-session-B");
  expect(screen.queryByText("content-of-session-A")).toBeNull();
  const fileCalls = fetch.mock.calls.filter(([p]) => String(p).includes("/file?"));
  expect(fileCalls.some(([p]) => String(p).includes("session_id=sid&"))).toBe(true);
  expect(fileCalls.some(([p]) => String(p).includes("session_id=sid-2&"))).toBe(true);
  // App 与 CLI 同名会话文件根不混用：CLI 会话 id 不同，请求带自己的 session_id。
  const cliFetch = fetch.mock.calls.filter(([p]) => String(p).includes("session_id=sid-2"));
  expect(cliFetch.length).toBeGreaterThan(0);
});

it("agy_r2 keeps the 200-scope file set and truncation when loading earlier messages", async () => {
  const { fetch } = install();
  const first = await response().json();
  first.files = [{ path: "/tmp/initial.md", lastSeq: 1, hits: 1, modified: false }];
  first.truncated = true;
  const second = await response().json();
  second.files = [
    { path: "/tmp/initial.md", lastSeq: 1, hits: 1, modified: false },
    { path: "/tmp/later.md", lastSeq: 2, hits: 1, modified: false },
  ];
  second.truncated = true;
  fetch.mockResolvedValueOnce(Response.json(first)).mockResolvedValueOnce(Response.json(second));
  render(detail());
  await screen.findByText("Transcript");
  fireEvent.click(screen.getByTestId("load-more"));
  await waitFor(() =>
    expect(fetch.mock.calls.some(([p]) => String(p).includes("limit=400"))).toBe(true)
  );
  fireEvent.click(screen.getByTestId("file-panel-button"));
  expect(await screen.findByRole("button", { name: /initial\.md/ })).toBeVisible();
  // 正文翻页返回的 400 档文件不得覆盖 200 档首屏文件集。
  expect(screen.queryByRole("button", { name: /later\.md/ })).toBeNull();
  expect(screen.getByTestId("file-scope-select")).toHaveValue("200");
});

it("agy_r2 file scope 403 clears old content and closes panel", async () => {
  const { fetch } = install();
  const body = await response().json();
  body.files = [{ path: "/tmp/initial.md", lastSeq: 1, hits: 1, modified: false }];
  fetch
    .mockResolvedValueOnce(Response.json(body))
    .mockResolvedValueOnce(new Response(null, { status: 403 }));
  render(detail());
  await screen.findByText("Transcript");
  fireEvent.click(screen.getByTestId("file-panel-button"));
  await screen.findByRole("button", { name: /initial\.md/ });
  fireEvent.change(screen.getByTestId("file-scope-select"), { target: { value: "500" } });
  await waitFor(() =>
    expect(
      fetch.mock.calls.some(
        ([p]) => String(p).includes("/session-files/guarded") && String(p).includes("limit=500")
      )
    ).toBe(true)
  );
  await screen.findByText(/身份已失效/);
  expect(screen.queryByText("Transcript")).toBeNull();
  expect(screen.queryByTestId("file-panel")).toBeNull();
  expect(screen.queryByRole("button", { name: /initial\.md/ })).toBeNull();
});

it("agy_r2 file scope unreadable response clears all file scopes and closes preview", async () => {
  const body = await response().json();
  body.messages[0].content = "[Report](report.md)";
  body.files = [{ path: "/tmp/initial.md", lastSeq: 1, hits: 1, modified: false }];
  let releasePreview!: (r: Response) => void;
  const scopeReleases: Array<(r: Response) => void> = [];
  const fetch = vi.fn((input: string) => {
    const url = String(input);
    if (url.includes("/channel"))
      return Promise.resolve(Response.json({ via: "lan", limited: false }));
    if (url.includes("/session-messages")) return Promise.resolve(Response.json(body));
    if (url.includes("/file?"))
      return new Promise<Response>((resolve) => (releasePreview = resolve));
    if (url.includes("/session-files/guarded") && url.includes("limit=500"))
      return new Promise<Response>((resolve) => scopeReleases.push(resolve));
    return Promise.resolve(Response.json({ files: [], truncated: false }));
  });
  vi.stubGlobal("fetch", fetch);
  render(detail());
  await screen.findByText("Report");
  fireEvent.click(screen.getByTestId("file-panel-button"));
  fireEvent.change(screen.getByTestId("file-scope-select"), { target: { value: "500" } });
  await waitFor(() => expect(scopeReleases.length).toBeGreaterThan(0));
  // 通过正文链接打开预览（预览挂载、500 档请求仍在途），随后返回不可读。
  fireEvent.click(screen.getByText("Report"));
  await waitFor(() => expect(screen.queryByTestId("sheet-content")).not.toBeNull());
  await waitFor(() =>
    expect(fetch.mock.calls.some(([p]) => String(p).includes("/file?"))).toBe(true)
  );
  // 打开预览后最新 500 请求仍在途；释放该请求的不可读响应。
  scopeReleases[scopeReleases.length - 1](
    Response.json({
      hostId: "host",
      antigravity: {
        sessionId: "sid",
        form: "app",
        reason: "cli_unavailable",
        pending: false,
        capabilities: { read: false },
      },
      files: [],
      truncated: false,
    })
  );
  await waitFor(() => expect(screen.queryByTestId("sheet-content")).toBeNull());
  releasePreview(Response.json({ content: "late", mime: "text/markdown", size: 4 }));
  await act(async () => {});
  expect(screen.queryByText("late")).toBeNull();
  // 500 档也不显示持续加载；切回 200 不得残留旧文件。
  expect(screen.queryByText("加载中…")).toBeNull();
  fireEvent.change(screen.getByTestId("file-scope-select"), { target: { value: "200" } });
  expect(screen.queryByRole("button", { name: /initial\.md/ })).toBeNull();
  expect(screen.queryByText("加载中…")).toBeNull();
});

it("agy_r2 non-empty file 403 keeps global markers while clearing current detail", async () => {
  const { fetch } = install();
  const body = await response().json();
  body.files = [{ path: "/tmp/initial.md", lastSeq: 1, hits: 1, modified: false }];
  fetch
    .mockResolvedValueOnce(Response.json(body))
    .mockResolvedValueOnce(Response.json({ error: "candidate_scope_denied" }, { status: 403 }));
  const marker = markerPrefix + "scope-sentinel";
  remember(marker, "action-1");
  render(detail());
  await screen.findByText("Transcript");
  fireEvent.click(screen.getByTestId("file-panel-button"));
  await screen.findByRole("button", { name: /initial\.md/ });
  fireEvent.change(screen.getByTestId("file-scope-select"), { target: { value: "500" } });
  await waitFor(() =>
    expect(
      fetch.mock.calls.some(
        ([p]) => String(p).includes("/session-files/guarded") && String(p).includes("limit=500")
      )
    ).toBe(true)
  );
  await screen.findByText(/身份已失效/);
  expect(screen.queryByRole("button", { name: /initial\.md/ })).toBeNull();
  // 非空 403 不是配对撤权：动作标记必须保留（清空会由空体 403 覆盖）。
  expect(recall(marker)).toBe("action-1");
});

it("agy_r2 empty file 403 clears global markers as pairing revocation", async () => {
  const { fetch } = install();
  const body = await response().json();
  body.files = [{ path: "/tmp/initial.md", lastSeq: 1, hits: 1, modified: false }];
  fetch
    .mockResolvedValueOnce(Response.json(body))
    .mockResolvedValueOnce(new Response(null, { status: 403 }));
  const marker = markerPrefix + "scope-sentinel-empty";
  remember(marker, "action-2");
  render(detail());
  await screen.findByText("Transcript");
  fireEvent.click(screen.getByTestId("file-panel-button"));
  await screen.findByRole("button", { name: /initial\.md/ });
  fireEvent.change(screen.getByTestId("file-scope-select"), { target: { value: "500" } });
  await screen.findByText(/身份已失效/);
  expect(recall(marker)).toBeUndefined();
});

it("agy_r2 late message poll cannot restore cache after file unreadable", async () => {
  const body = await response().json();
  body.files = [{ path: "/tmp/initial.md", lastSeq: 1, hits: 1, modified: false }];
  let messageCalls = 0;
  let releaseLate!: (r: Response) => void;
  let releaseScope!: (r: Response) => void;
  const fetch = vi.fn((input: string) => {
    const url = String(input);
    if (url.includes("/channel"))
      return Promise.resolve(Response.json({ via: "lan", limited: false }));
    if (url.includes("/session-messages")) {
      messageCalls += 1;
      if (messageCalls === 1) return Promise.resolve(Response.json(body));
      return new Promise<Response>((resolve) => (releaseLate = resolve));
    }
    if (url.includes("/session-files/guarded") && url.includes("limit=500"))
      return new Promise<Response>((resolve) => (releaseScope = resolve));
    return Promise.resolve(Response.json({ files: [], truncated: false }));
  });
  vi.stubGlobal("fetch", fetch);
  render(detail());
  await screen.findByText("Transcript");
  fireEvent.click(screen.getByTestId("file-panel-button"));
  await screen.findByRole("button", { name: /initial\.md/ });
  // 先发正文刷新（在途），再让文件档位返回不可读，最后释放迟到正文。
  fireEvent.focus(window);
  fireEvent.change(screen.getByTestId("file-scope-select"), { target: { value: "500" } });
  await waitFor(() => expect(releaseLate).toBeDefined());
  await waitFor(() => expect(releaseScope).toBeDefined());
  releaseScope(
    Response.json({
      hostId: "host",
      antigravity: {
        sessionId: "sid",
        form: "app",
        reason: "cli_unavailable",
        pending: false,
        capabilities: { read: false },
      },
      files: [],
      truncated: false,
    })
  );
  // 等待不可读被处理：500 档不再显示加载态且旧文件消失。
  await waitFor(() => {
    expect(screen.queryByRole("button", { name: /initial\.md/ })).toBeNull();
    expect(screen.queryByText("加载中…")).toBeNull();
  });
  releaseLate(Response.json(body));
  await act(async () => {});
  expect(screen.queryByRole("button", { name: /initial\.md/ })).toBeNull();
  // 旧正文若恢复的是 200 档缓存，切回 200 也不得出现。
  fireEvent.change(screen.getByTestId("file-scope-select"), { target: { value: "200" } });
  expect(screen.queryByRole("button", { name: /initial\.md/ })).toBeNull();
  expect(screen.queryByText("加载中…")).toBeNull();
});

it("agy_r3 503 after first load preserves verified content instead of clearing", async () => {
  const { fetch } = install();
  let calls = 0;
  fetch.mockImplementation(async (input: string) => {
    if (String(input).includes("/channel")) return Response.json({ via: "lan", limited: false });
    calls += 1;
    if (calls === 1) return response();
    return new Response(null, { status: 503 });
  });
  render(detail());
  await screen.findByText("Transcript");
  fireEvent.focus(window);
  await act(async () => {});
  // 503 不当作目标丢失：已核实正文与官方入口保留，不出现错误态。
  expect(screen.getByText("Transcript")).toBeVisible();
  expect(screen.getByText("打开官方实例")).toBeVisible();
  expect(screen.queryByText(/无法读取正文/)).toBeNull();
});

it("agy_r2 non-JSON non-empty preview 403 keeps global markers", async () => {
  const { fetch } = install();
  const body = await response().json();
  body.files = [{ path: "/tmp/initial.md", lastSeq: 1, hits: 1, modified: false }];
  fetch
    .mockResolvedValueOnce(Response.json(body))
    .mockResolvedValueOnce(new Response("<html>proxy forbidden</html>", { status: 403 }));
  const marker = markerPrefix + "scope-sentinel-preview";
  remember(marker, "action-3");
  render(detail());
  await screen.findByText("Transcript");
  fireEvent.click(screen.getByTestId("file-panel-button"));
  fireEvent.click(await screen.findByRole("button", { name: /initial\.md/ }));
  await screen.findByText(/身份已失效/);
  // 非空但非 JSON 的 403 不是配对撤权：动作标记必须保留。
  expect(recall(marker)).toBe("action-3");
});

it("agy_r2 empty preview 403 clears global markers", async () => {
  const { fetch } = install();
  const body = await response().json();
  body.files = [{ path: "/tmp/initial.md", lastSeq: 1, hits: 1, modified: false }];
  fetch
    .mockResolvedValueOnce(Response.json(body))
    .mockResolvedValueOnce(new Response(null, { status: 403 }));
  const marker = markerPrefix + "scope-sentinel-preview-empty";
  remember(marker, "action-4");
  render(detail());
  await screen.findByText("Transcript");
  fireEvent.click(screen.getByTestId("file-panel-button"));
  fireEvent.click(await screen.findByRole("button", { name: /initial\.md/ }));
  await screen.findByText(/身份已失效/);
  expect(recall(marker)).toBeUndefined();
});

it("agy_r2 preview 403 body read failure keeps global markers", async () => {
  const { fetch } = install();
  const body = await response().json();
  body.files = [{ path: "/tmp/initial.md", lastSeq: 1, hits: 1, modified: false }];
  fetch.mockResolvedValueOnce(Response.json(body)).mockResolvedValueOnce({
    ok: false,
    status: 403,
    headers: new Headers(),
    text: () => Promise.reject(new Error("stream aborted")),
  } as unknown as Response);
  const marker = markerPrefix + "scope-sentinel-read-fail";
  remember(marker, "action-5");
  render(detail());
  await screen.findByText("Transcript");
  fireEvent.click(screen.getByTestId("file-panel-button"));
  fireEvent.click(await screen.findByRole("button", { name: /initial\.md/ }));
  await screen.findByText(/身份已失效/);
  expect(recall(marker)).toBe("action-5");
});

it("agy_r2 preview JSON null 403 keeps global markers", async () => {
  const { fetch } = install();
  const body = await response().json();
  body.files = [{ path: "/tmp/initial.md", lastSeq: 1, hits: 1, modified: false }];
  fetch
    .mockResolvedValueOnce(Response.json(body))
    .mockResolvedValueOnce(new Response("null", { status: 403 }));
  const marker = markerPrefix + "scope-sentinel-null";
  remember(marker, "action-6");
  render(detail());
  await screen.findByText("Transcript");
  fireEvent.click(screen.getByTestId("file-panel-button"));
  fireEvent.click(await screen.findByRole("button", { name: /initial\.md/ }));
  await screen.findByText(/身份已失效/);
  expect(recall(marker)).toBe("action-6");
});

it.each(["valid", "other_host", "revoked", "invalid_url"] as const)(
  "agy_r6_official_recheck_409_%s",
  async (kind) => {
    let release!: (r: Response) => void;
    const lookup = vi.fn(
      (_input: string, _init?: RequestInit) =>
        new Promise<Response>((resolve) => {
          release = resolve;
        })
    );
    const { fetch } = install(lookup);
    const page = await response().json();
    page.files = [{ path: "/tmp/result.md" }];
    fetch
      .mockResolvedValueOnce(Response.json(page))
      .mockResolvedValueOnce(Response.json({ content: "preview", mime: "text/markdown", size: 7 }))
      .mockResolvedValueOnce(new Response(null, { status: 409 }));
    render(detail());
    await openListedFile();
    expect(await screen.findByText("preview")).toBeVisible();
    expect(screen.getByText("打开官方实例")).toBeVisible();
    fireEvent.focus(window);
    await screen.findByText(/身份已失效/);
    await waitFor(() => expect(lookup).toHaveBeenCalledOnce());
    const [input, init] = lookup.mock.calls[0];
    expect(new URL(input, location.origin).searchParams.get("expected_host_id")).toBe("host");
    expect(init?.method ?? "GET").toBe("GET");
    expect(screen.queryByText("打开官方实例")).toBeNull();
    expect(screen.queryByText("preview")).toBeNull();
    const key = "tuvis.agy.official.host";
    expect(sessionStorage.getItem(key)).toBeNull();
    const next = "https://antigravity.google.com/r/rechecked";
    await act(async () =>
      release(
        kind === "revoked"
          ? new Response(null, { status: 403 })
          : Response.json({
              hostId: kind === "other_host" ? "foreign" : "host",
              officialUrl: kind === "invalid_url" ? "https://example.invalid/r/foreign" : next,
            })
      )
    );
    if (kind === "valid") expect(await screen.findByText("打开官方实例")).toBeVisible();
    else expect(screen.queryByText("打开官方实例")).toBeNull();
    expect(sessionStorage.getItem(key)).toBe(kind === "valid" ? next : null);
    expect(screen.queryByText("Transcript")).toBeNull();
  }
);

it.each(["send", "approve"])(
  "agy_r6_t07_f1 App ignores a legacy %s ticket while preserving official navigation",
  async (kind) => {
    const { fetch, click } = install();
    const control = {
      hostId: "host",
      sessionId: "sid",
      form: "app",
      phase: "unknown",
      allowed: [],
      reason: "antigravity_read_only",
    };
    fetch.mockImplementation(async (path, init) => {
      if (init?.method === "POST") return Response.json({});
      if (path.includes("/session-messages")) return response({ control, pending: false });
      return Response.json({
        ...control,
        reason: undefined,
        viewId: "legacy",
        turn: "t",
        binding: "app-token",
        phase: kind === "send" ? "idle" : "blocked",
        allowed: [kind],
        pending:
          kind === "approve"
            ? {
                turn: "t",
                revision: "v",
                type: "permission",
                summary: "legacy permission",
                id: "p",
                choices: ["approve"],
                questions: [],
              }
            : undefined,
      });
    });
    render(detail({ status: "idle" }));
    await screen.findByText("Transcript");
    await act(async () => {});
    const editor = screen.queryByRole("textbox");
    if (editor) {
      fireEvent.change(editor, { target: { value: "legacy" } });
      const send = screen.queryByRole("button", { name: "发送" });
      if (send) fireEvent.click(send);
    }
    expect.soft(editor).toBeNull();
    expect.soft(screen.queryByText("legacy permission")).toBeNull();
    fireEvent.click(screen.getByText("打开官方实例"));
    await waitFor(() => expect(click).toHaveBeenCalledTimes(1));
    expect(fetch.mock.calls.filter(([, i]) => i?.method === "POST")).toHaveLength(0);
  }
);

it("agy_r6_t07_f1 App restores a historical receipt with GET only", async () => {
  const { fetch } = install();
  const key = markerPrefix + JSON.stringify(["host", "sid", "app", "send", "old-view"]);
  const id = "11111111-2222-4333-8444-555555555555";
  remember(key, id);
  try {
    fetch.mockImplementation(async (path) => {
      if (path.includes("/session-messages")) return response({ pending: false });
      if (path.includes("/antigravity/receipt?"))
        return Response.json({ hostId: "host", sessionId: "sid", actionId: id, state: "unknown" });
      throw Error("unexpected " + path);
    });
    render(detail({ status: "idle" }));
    await screen.findByText("Transcript");
    await waitFor(() =>
      expect(
        fetch.mock.calls.some(
          ([path]) => path.includes("/antigravity/receipt?") && path.includes(id)
        )
      ).toBe(true)
    );
    expect(screen.queryByRole("textbox")).toBeNull();
    expect(screen.queryByTestId("agy-confirm-not-observed")).toBeNull();
    expect(fetch.mock.calls.filter(([, i]) => i?.method === "POST")).toHaveLength(0);
  } finally {
    remember(key);
  }
});

it.each(["send", "approve"])(
  "agy_r6_t07_f2 outer takeover denial revokes %s until a fresh view",
  async (kind) => {
    const { fetch } = install();
    const control = {
      hostId: "host",
      sessionId: "sid",
      form: "cli",
      phase: "unknown",
      allowed: [],
      reason: "antigravity_read_only",
    };
    const grant = (ticket: string) =>
      Response.json({
        ...control,
        reason: undefined,
        viewId: "v",
        turn: "t",
        binding: (kind === "send" ? "s-" : "d-") + ticket,
        allowed: [kind],
        phase: kind === "send" ? "idle" : "blocked",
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
      });
    let disabled = false,
      reads = 0,
      views = 0;
    const release: Array<() => void> = [];
    fetch.mockImplementation(async (path, init) => {
      if (init?.method === "POST") return Response.json({});
      if (path.includes("session-messages")) {
        const generationRef = "g" + ++reads;
        const send = disabled
          ? {
              availability: "blocked",
              reasonCode: "takeover_disabled",
              recovery: "setup",
              generationRef,
            }
          : {
              availability: "needs_check",
              reasonCode: "check_required",
              recovery: "recheck",
              generationRef,
            };
        const body = await response({
          form: "cli",
          pending: false,
          control,
          operationStatus: { send },
        }).json();
        body.messages[0].content = "body-" + reads;
        return Response.json(body);
      }
      if (++views === 1) return grant("original");
      return new Promise<Response>((resolve) => release.push(() => resolve(grant("renewed"))));
    });
    render(detail({ form: "cli", status: "idle" }));
    const button = () =>
      screen.queryByRole("button", { name: kind === "send" ? "发送" : "允许一次" });
    if (kind === "send") {
      await waitFor(() => expect(screen.queryByTestId("agy-send-unavailable")).toBeNull());
      const editor = screen.getByRole("textbox");
      fireEvent.change(editor, { target: { value: "local" } });
    }
    await waitFor(() => expect(button()).toBeEnabled());
    const refresh = async () => {
      const next = reads + 1;
      fireEvent.click(screen.getByTestId("load-more"));
      await screen.findByText("body-" + next);
    };
    await refresh();
    expect(views).toBe(1);
    expect(button()).toBeEnabled();
    disabled = true;
    await refresh();
    if (kind === "send") expect.soft(button()).toBeDisabled();
    else expect.soft(button()).toBeNull();
    await act(async () => {
      release.splice(0).forEach((resolve) => resolve());
    });
    if (kind === "send") expect.soft(button()).toBeDisabled();
    else expect.soft(button()).toBeNull();
    disabled = false;
    await refresh();
    if (kind === "send") expect.soft(button()).toBeDisabled();
    else expect.soft(button()).toBeNull();
    expect.soft(release.length).toBeGreaterThan(0);
    await act(async () => {
      release.splice(0).forEach((resolve) => resolve());
    });
    await waitFor(() => expect(button()).toBeEnabled());
    expect(fetch.mock.calls.filter(([, i]) => i?.method === "POST")).toHaveLength(0);
  }
);

it.each([
  ["send", "a-old", "old-turn"],
  ["send", "d-old", "old-turn"],
  ["send", "opaque", {}],
  ["approve", "a-ticket", "old-turn"],
])(
  "agy_r6_t07_f2 rejects mismatched %s ticket %s before a product POST",
  async (kind, binding, turn) => {
    const { fetch } = install();
    const control = {
      hostId: "host",
      sessionId: "sid",
      form: "cli",
      phase: "unknown",
      allowed: [],
      reason: "antigravity_read_only",
    };
    fetch.mockImplementation(async (path, init) => {
      if (path.includes("session-messages"))
        return response({ form: "cli", pending: false, control });
      if (init?.method === "POST") return Response.json({});
      const approval = kind === "approve";
      return Response.json({
        ...control,
        reason: undefined,
        viewId: "v",
        turn,
        binding,
        allowed: [kind],
        phase: approval ? "blocked" : "idle",
        ...(approval
          ? {
              operationStatus: {
                approve: {
                  availability: "ready",
                  reasonCode: "ready",
                  recovery: "none",
                  generationRef: "g1",
                },
              },
              pending: {
                id: "request",
                revision: "r",
                turn,
                summary: "check",
                choices: ["approve"],
                type: "permission",
                questions: [],
              },
            }
          : {}),
      });
    });
    render(detail({ form: "cli", status: "idle" }));
    await screen.findByText("Transcript");
    await waitFor(() =>
      expect(fetch.mock.calls.some(([path]) => path.includes("/antigravity/view?"))).toBe(true)
    );
    await act(async () => {});
    const box = screen.queryByRole("textbox");
    if (box) fireEvent.change(box, { target: { value: "only local" } });
    const action = screen.queryByRole("button", { name: kind === "approve" ? "允许一次" : "发送" });
    if (action)
      await act(async () => {
        fireEvent.click(action);
      });
    if (kind === "send") expect(action).toBeDisabled();
    else expect(action).toBeNull();
    expect(fetch.mock.calls.filter(([, i]) => i?.method === "POST")).toHaveLength(0);
  }
);

it.each(["old", "missing", "restart", "read"] as const)(
  "agy_r6_pc paired CLI detail with %s server response",
  async (mode) => {
    const { fetch } = install();
    const control = {
      hostId: "host",
      sessionId: "sid",
      form: "cli",
      phase: "unknown",
      allowed: [],
      reason: "antigravity_read_only",
    };
    fetch.mockImplementation(async (path, init) => {
      if (path.includes("session-messages"))
        return response({ form: "cli", pending: false, control });
      if (init?.method === "POST")
        return Response.json({
          hostId: "host",
          sessionId: "sid",
          actionId: JSON.parse(String(init.body)).actionId,
          state: "accepted",
        });
      if (mode !== "read")
        return Response.json({
          ...control,
          preToolReason:
            mode === "old"
              ? undefined
              : mode === "missing"
                ? "approval_record_missing"
                : "approval_test_restart_required",
        });
      return Response.json({
        ...control,
        viewId: "v",
        turn: "t",
        binding: "d-pretool-read.sig",
        phase: "blocked",
        sendState: "window_busy",
        reason: "decision_pending",
        checkScope: "a".repeat(64),
        allowed: ["approve"],
        operationStatus: {
          approve: {
            availability: "ready",
            reasonCode: "ready",
            recovery: "none",
            generationRef: "g",
          },
        },
        preToolFile: { fileName: "demo.txt", startLine: 1, endLine: 2, byteOffset: null },
        preToolRemainingMs: 20000,
        pending: {
          turn: "t",
          id: "item",
          revision: "rev",
          type: "preToolReadFile",
          summary: "read_file",
          choices: ["approve"],
          questions: [],
        },
      });
    });
    render(detail({ form: "cli", status: "processing" }));
    await screen.findByText("Transcript");
    await waitFor(() =>
      expect(fetch.mock.calls.some(([path]) => path.includes("/antigravity/view?"))).toBe(true)
    );
    await act(async () => {});
    if (mode === "restart")
      expect(await screen.findByText(/请使用启用后新开的测试服务/)).toBeTruthy();
    if (mode === "missing") expect(await screen.findByText(/缺少与本次读取匹配/)).toBeTruthy();
    expect(screen.queryByRole("button", { name: "拒绝" })).toBeNull();
    expect(fetch.mock.calls.filter(([, i]) => i?.method === "POST")).toHaveLength(0);
    if (mode !== "read") {
      expect(screen.queryByRole("button", { name: "允许一次" })).toBeNull();
      return;
    }
    expect(await screen.findByText("demo.txt")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "允许一次" }));
    expect(await screen.findByText(/已转交，原工具尚未确认结果/)).toBeTruthy();
    expect(fetch.mock.calls.filter(([, i]) => i?.method === "POST")).toHaveLength(1);
  }
);
