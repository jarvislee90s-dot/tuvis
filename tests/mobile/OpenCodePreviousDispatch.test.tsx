import { rememberConfirmedHostId, resetConfirmedHostIdForTests } from "@/mobile/api";
import { flushSync } from "react-dom";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import OpenCodeNativePanel, { resetSendAnchorMemoryForTests } from "@/mobile/OpenCodeNativePanel";
import { resetQueueControlMemoryForTests } from "@/mobile/OpenCodeNativeQueue";
import { resetActionAnchorMemoryForTests } from "@/mobile/opencodeActionAnchors";
import { MockEventSource } from "./eventSourceMock";
import i18n from "@/i18n";

function reload() {
  cleanup();
  resetActionAnchorMemoryForTests();
  resetQueueControlMemoryForTests();
}
beforeEach(async () => {
  resetSendAnchorMemoryForTests();
  await i18n.changeLanguage("zh");
  sessionStorage.clear();
  MockEventSource.reset();
  vi.stubGlobal("EventSource", MockEventSource);
});
afterEach(() => {
  resetConfirmedHostIdForTests();
  reload();
  sessionStorage.clear();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

const header = "x-opencode-previous-dispatch-revision";
const draft = "我的新草稿";
const panel = (win = "a") => (
  <OpenCodeNativePanel expectedHostId="fixture-host" sessionId="s" windowIdentity={win} />
);
const send = () => screen.getByTestId("native-send");
const priority = () => screen.getByTestId("outbox-prioritize-local");
async function typeDraft() {
  fireEvent.change(await screen.findByTestId("native-input"), { target: { value: draft } });
}
function localItem(textSummary: string, reasonCode = "") {
  return {
    actionId: "local",
    state: "queued",
    owner: "tuvis",
    textSummary,
    attachmentCount: 0,
    rowRevision: "row-1",
    reasonCode,
  };
}
function fixture(overrides: Record<string, unknown> = {}, queued = false) {
  const confirm = vi.spyOn(window, "confirm").mockReturnValue(true);
  const view: Record<string, unknown> = {
    sessionId: "s",
    revision: 1,
    complete: true,
    route: "opencode_native",
    routeReasonCode: null,
    capabilities: { send: { allowed: true, evidence: "prompt", reasonCode: null } },
    operationDecisions: { send: { compatibility: "supported", allowed: true } },
    readCapabilities: { readActionList: true, readOutbox: true, verifyAction: true },
    messages: [],
    pending: [],
    inbox: [],
    files: {},
    runtimeState: "idle:succeeded",
    capabilityRevision: "cap-1",
    objectRevision: "turn",
    previousDispatchReason: "previous_dispatch_waiting",
    previousDispatchRevision: "offer-1",
    ...overrides,
  };
  const items = queued ? [localItem("选中的消息", "previous_dispatch_manual_only")] : [];
  const posts: {
    headers: Headers;
    url: URL;
    body: { actionId: string; bindingToken: string; operation: Record<string, unknown> };
  }[] = [];
  const beforeView = vi.fn(async () => {});
  const respond = vi.fn((id: string): Response | Promise<Response> =>
    Response.json({ actionId: id, state: "confirmed" })
  );
  const outbox = vi.fn((): Response | Promise<Response> =>
    Response.json({ sessionId: "s", revision: 1, paused: false, items })
  );
  const list = vi.fn(() => Response.json([]));
  const review = vi.fn((url: URL): Response | Promise<Response> =>
    verify(url.pathname.split("/actions/")[1].split("/")[0])
  );
  const verify = vi.fn((id: string) => Response.json({ actionId: id, state: "unconfirmed" }));
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = new URL(String(input), "http://localhost");
      const win = url.searchParams.get("windowIdentity");
      if (url.pathname.endsWith("/actions") && init?.method === "POST") {
        const body = JSON.parse(String(init.body));
        posts.push({ headers: new Headers(init.headers), url, body });
        return respond(body.actionId);
      }
      if (url.pathname.endsWith("/view")) {
        await beforeView();
        return Response.json({ ...view, bindingToken: "binding-" + win });
      }
      if (url.pathname.endsWith("/outbox")) return outbox();
      if (url.pathname.endsWith("/actions")) return win ? Response.json([]) : list();
      if (url.pathname.includes("/actions/")) return review(url);
      throw Error(String(input));
    })
  );
  const result = render(panel());
  return { list, review, items, confirm, view, posts, respond, verify, result, beforeView, outbox };
}

it("空队列仍解释前序，取消不落锚，确认只提交一次新正文", async () => {
  const { confirm, posts } = fixture();
  await typeDraft();
  await waitFor(() => expect(send()).toBeEnabled());
  const before = { ...sessionStorage };
  expect(JSON.stringify(before)).not.toMatch(/offer-1|我的新草稿/);
  confirm.mockReturnValueOnce(false);
  fireEvent.click(send());
  expect(posts).toHaveLength(0);
  expect({ ...sessionStorage }).toEqual(before);
  expect(screen.getByTestId("previous-dispatch")).toHaveTextContent("上一条");
  fireEvent.click(send());
  expect(confirm).toHaveBeenCalledTimes(2);
  expect(posts).toHaveLength(1);
  expect(posts[0].headers.get(header)).toBe("offer-1");
  expect(posts[0].headers.get("x-opencode-capability-revision")).toBe("cap-1");
  expect(posts[0].url.searchParams.get("windowIdentity")).toBe("a");
  expect(posts[0].body).toMatchObject({
    bindingToken: "binding-a",
    operation: { kind: "send", delivery: "queue", text: draft },
  });
  await waitFor(() => expect(screen.getByTestId("native-input")).toHaveValue(""));
});
it("只发所选未发项，行修订和前序修订同时冻结", async () => {
  const { confirm, posts } = fixture({ previousDispatchReason: "previous_dispatch_revoked" }, true);
  await screen.findByTestId("outbox-prioritize-local");
  // 队列行先挂载，面板收到本视图的队列快照后才放行前序确认。
  await waitFor(() => expect(priority()).toBeEnabled());
  const before = { ...sessionStorage };
  expect(JSON.stringify(before)).not.toMatch(/offer-1|我的新草稿/);
  confirm.mockReturnValueOnce(false);
  fireEvent.click(priority());
  expect(posts).toHaveLength(0);
  expect({ ...sessionStorage }).toEqual(before);
  fireEvent.click(priority());
  expect(confirm).toHaveBeenCalledWith(expect.stringContaining("选中的消息"));
  expect(posts).toHaveLength(1);
  expect(posts[0].headers.get(header)).toBe("offer-1");
  expect(posts[0].headers.get("x-opencode-outbox-row-revision")).toBe("row-1");
  expect(posts[0].headers.has("x-opencode-object-revision")).toBe(false);
  expect(posts[0].body.operation).toEqual({
    kind: "prioritize_outbox",
    expectedState: "idle",
    targetActionId: "local",
  });
  expect(posts[0].body.actionId).not.toBe("local");
  await waitFor(() => expect(priority()).toBeEnabled());
});
it.each(["previous_dispatch_owner_required", "previous_dispatch_unverified"])(
  "无权或缺证 %s 两入口都禁用",
  async (reason) => {
    const { posts, confirm } = fixture(
      { previousDispatchReason: reason, previousDispatchRevision: undefined },
      true
    );
    await typeDraft();
    await screen.findByTestId("outbox-prioritize-local");
    expect(send()).toBeDisabled();
    expect(priority()).toBeDisabled();
    expect(screen.getByTestId("previous-dispatch")).toHaveTextContent(
      reason.endsWith("required") ? "原设备" : "核对"
    );
    expect(posts).toHaveLength(0);
    expect(confirm).not.toHaveBeenCalled();
  }
);

it.each([
  { previousDispatchRevision: undefined },
  { capabilityRevision: null },
  { runtimeState: "unknown" },
  {
    pending: [
      {
        kind: "permission",
        id: "p1",
        title: "测试待办",
        decisions: ["once", "reject"],
        context_token: "fixture",
      },
    ],
  },
  { pendingUnavailable: "OC_READ_BUSY" },
  { permissionsUnavailable: "OC_READ_BUSY" },
  { complete: false },
  { bindingRequired: true },
  { operationDecisions: { send: { compatibility: "supported", allowed: false } } },
])("旧确认与缺证、待办不可读或权限变化不能组合 %o", async (change) => {
  const { posts, confirm } = fixture(change, true);
  await typeDraft();
  await screen.findByTestId("outbox-preview-local");
  expect(send()).toBeDisabled();
  if ("runtimeState" in change) expect(screen.queryByTestId("outbox-prioritize-local")).toBeNull();
  else expect(priority()).toBeDisabled();
  expect(screen.getByTestId("previous-dispatch")).toHaveTextContent("刷新");
  expect(posts).toEqual([]);
  expect(confirm).not.toHaveBeenCalled();
});

it.each(["running", "idle"])(
  "旧服务或确认已不适用 %s 仍走既有通道且不附头",
  async (runtimeState) => {
    const { posts, confirm } = fixture(
      { runtimeState, previousDispatchReason: undefined, previousDispatchRevision: undefined },
      true
    );
    await typeDraft();
    await screen.findByTestId("outbox-preview-local");
    if (runtimeState === "running")
      expect(screen.queryByTestId("outbox-prioritize-local")).toBeNull();
    expect(screen.queryByTestId("previous-dispatch")).toBeNull();
    fireEvent.click(send());
    expect(posts).toHaveLength(1);
    expect(posts[0].headers.has(header)).toBe(false);
    expect(posts[0].body.operation.delivery).toBe("queue");
    expect(confirm).not.toHaveBeenCalled();
    await waitFor(() => expect(screen.getByTestId("native-input")).toHaveValue(""));
  }
);

it("确认中编辑草稿或切窗不建锚、不改投", async () => {
  const { posts, confirm, result, items } = fixture();
  await typeDraft();
  await waitFor(() => expect(send()).toBeEnabled());
  confirm.mockImplementationOnce(() => {
    fireEvent.change(screen.getByTestId("native-input"), { target: { value: "新的内容" } });
    return true;
  });
  fireEvent.click(send());
  expect(posts).toEqual([]);
  items.push(localItem("待发"));
  fireEvent.click(screen.getByText("刷新状态"));
  await waitFor(() => expect(priority()).toBeEnabled());
  expect(send()).toBeDisabled();
  confirm.mockImplementationOnce(() => {
    result.unmount();
    render(panel("b"));
    return true;
  });
  fireEvent.click(priority());
  await screen.findByTestId("native-input");
  expect(posts).toEqual([]);
  expect(JSON.stringify(sessionStorage)).not.toContain("outboxControl");
});

it.each(["OC_BINDING_STALE", "OC_ACTION_CONFLICT"])(
  "确定拒绝 %s 清锚保稿，刷新后须重新确认",
  async (error) => {
    const { posts, confirm, view, respond } = fixture();
    await typeDraft();
    await waitFor(() => expect(send()).toBeEnabled());
    respond.mockImplementationOnce(() => {
      view.previousDispatchRevision = "offer-2";
      return Response.json({ error }, { status: 409 });
    });
    fireEvent.click(send());
    expect(await screen.findByTestId("native-receipt-rejected")).toHaveTextContent("刷新");
    await waitFor(() => expect(send()).toBeEnabled());
    expect(screen.getByTestId("native-input")).toHaveValue(draft);
    expect(posts).toHaveLength(1);
    expect(sessionStorage.getItem("tuvis.opencodeNative.action.s.window.a")).toBeNull();
    fireEvent.click(send());
    expect(confirm).toHaveBeenCalledTimes(2);
    expect(posts.map((x) => x.headers.get(header))).toEqual(["offer-1", "offer-2"]);
    expect(posts[1].body.actionId).not.toBe(posts[0].body.actionId);
    await waitFor(() => expect(screen.getByTestId("native-input")).toHaveValue(""));
  }
);

it("断链跨刷新切回原窗只核对原 ID，获得新证据后再确认", async () => {
  const { posts, respond, verify, view } = fixture();
  await typeDraft();
  await waitFor(() => expect(send()).toBeEnabled());
  respond.mockImplementationOnce(() => {
    throw Error("offline");
  });
  fireEvent.click(send());
  await screen.findByTestId("native-verify");
  expect(posts).toHaveLength(1);
  const id = posts[0].body.actionId;
  expect(sessionStorage.getItem("tuvis.opencodeNative.action.s.window.a")).toBe(id);
  expect(JSON.stringify(sessionStorage)).not.toMatch(/offer-1|我的新草稿/);
  reload();
  render(panel("b"));
  await typeDraft();
  await waitFor(() => expect(send()).toBeEnabled());
  reload();
  view.previousDispatchRevision = "offer-2";
  render(panel());
  await typeDraft();
  await waitFor(() => expect(verify).toHaveBeenCalledWith(id));
  expect(send()).toBeDisabled();
  expect(posts).toHaveLength(1);
  verify.mockImplementationOnce((id) => Response.json({ actionId: id, state: "confirmed" }));
  fireEvent.click(await screen.findByTestId("native-verify"));
  await waitFor(() => expect(send()).toBeEnabled());
  fireEvent.click(send());
  expect(posts).toHaveLength(2);
  expect(posts[1].body.actionId).not.toBe(id);
  expect(posts[1].headers.get(header)).toBe("offer-2");
  await waitFor(() => expect(screen.getByTestId("native-input")).toHaveValue(""));
});

it("刷新确认资格同时读取当前行，不能只替换前序修订", async () => {
  const { view, posts, items } = fixture({}, true);
  await screen.findByTestId("outbox-prioritize-local");
  await waitFor(() => expect(priority()).toBeEnabled());
  view.previousDispatchRevision = "offer-2";
  view.previousDispatchReason = "previous_dispatch_revoked";
  items[0].rowRevision = "row-2";
  fireEvent.click(screen.getByText("刷新状态"));
  await screen.findByText(/原设备已失效/);
  await waitFor(() => expect(priority()).toBeEnabled());
  fireEvent.click(priority());
  expect(posts[0].headers.get(header)).toBe("offer-2");
  expect(posts[0].headers.get("x-opencode-outbox-row-revision")).toBe("row-2");
  await waitFor(() => expect(priority()).toBeEnabled());
});

it("队列确认断链跨刷新保留原控制锚，只核对不复投，确认未发后可重新选择", async () => {
  const { verify, respond, posts, view } = fixture({}, true);
  await typeDraft();
  await waitFor(() => expect(priority()).toBeEnabled());
  respond.mockImplementationOnce(() => {
    throw Error("offline");
  });
  fireEvent.click(priority());
  const id = posts[0].body.actionId;
  await screen.findByTestId("outbox-unknown");
  expect(sessionStorage.getItem("tuvis.opencodeNative.outboxControl.s.window.a")).toBe(id);
  expect(JSON.stringify(sessionStorage)).not.toMatch(/row-1|offer-1|我的新草稿|选中的消息/);
  reload();
  render(panel());
  await typeDraft();
  await waitFor(() => expect(verify).toHaveBeenCalledWith(id));
  expect(priority()).toBeDisabled();
  expect(send()).toBeDisabled();
  expect(posts).toHaveLength(1);
  view.previousDispatchRevision = "offer-2";
  view.previousDispatchReason = "previous_dispatch_revoked";
  verify.mockImplementationOnce((id) =>
    Response.json({ actionId: id, state: "not_sent", reasonCode: "OC_ACTION_CONFLICT" })
  );
  fireEvent.click(within(screen.getByTestId("outbox-unknown")).getAllByRole("button")[0]);
  await waitFor(() => expect(priority()).toBeEnabled());
  fireEvent.click(screen.getByText("刷新状态"));
  await screen.findByText(/原设备已失效/);
  await waitFor(() => expect(priority()).toBeEnabled());
  fireEvent.click(priority());
  expect(posts).toHaveLength(2);
  expect(posts[1].body.actionId).not.toBe(id);
  expect(posts[1].headers.get(header)).toBe("offer-2");
  await waitFor(() => expect(priority()).toBeEnabled());
});

it("队列撤回无需前序确认且不附头", async () => {
  const { confirm, posts } = fixture(
    {
      previousDispatchReason: "previous_dispatch_owner_required",
      previousDispatchRevision: undefined,
    },
    true
  );
  fireEvent.click(await screen.findByTestId("outbox-retract-local"));
  expect(posts).toHaveLength(1);
  expect(posts[0].body.operation.kind).toBe("retract_outbox");
  expect(posts[0].headers.has(header)).toBe(false);
  expect(confirm).not.toHaveBeenCalled();
  await waitFor(() => expect(screen.getByTestId("outbox-retract-local")).toBeEnabled());
});

it("上传不附确认头，取消保留附件，确定拒绝后新确认仍提交原对象", async () => {
  const uploadHeaders = new Headers();
  vi.stubGlobal(
    "XMLHttpRequest",
    class {
      upload = {};
      status = 200;
      responseText = JSON.stringify({ objectId: "sealed-1", path: "/synthetic/test.txt", size: 1 });
      onload?: () => void;
      open(_method: string, url: string) {
        expect(url).toContain("windowIdentity=a");
      }
      setRequestHeader(k: string, v: string) {
        uploadHeaders.set(k, v);
      }
      send() {
        this.onload?.();
      }
      abort() {}
    }
  );
  const { confirm, posts, respond, view } = fixture({
    operationDecisions: {
      send: { compatibility: "supported", allowed: true },
      attachments: { compatibility: "supported", allowed: true },
    },
  });
  await typeDraft();
  fireEvent.change(await screen.findByTestId("native-file-input"), {
    target: { files: [new File(["a"], "test.txt")] },
  });
  await waitFor(() => expect(screen.getByTestId("native-attachment").dataset.status).toBe("ready"));
  expect(uploadHeaders.has(header)).toBe(false);
  await waitFor(() => expect(send()).toBeEnabled());
  confirm.mockReturnValueOnce(false);
  fireEvent.click(send());
  expect(posts).toHaveLength(0);
  expect(screen.getByTestId("native-attachment")).toBeInTheDocument();
  respond.mockImplementationOnce(() => {
    view.previousDispatchRevision = "offer-2";
    return Response.json({ error: "OC_BINDING_STALE" }, { status: 409 });
  });
  fireEvent.click(send());
  await screen.findByTestId("native-receipt-rejected");
  await waitFor(() => expect(send()).toBeEnabled());
  expect(JSON.stringify(sessionStorage)).not.toMatch(/sealed-1|offer-1|我的新草稿|test.txt/);
  fireEvent.click(send());
  expect(posts.map((x) => x.body.operation.attachmentPaths)).toEqual([["sealed-1"], ["sealed-1"]]);
  expect(posts.map((x) => x.headers.get(header))).toEqual(["offer-1", "offer-2"]);
  await waitFor(() => expect(screen.queryByTestId("native-attachment")).toBeNull());
});

it.each(["send", "priority"])("409 后刷新未返回，不再开放同一视图的确认 %s", async (kind) => {
  const { respond, posts, view, beforeView } = fixture({}, kind === "priority");
  await typeDraft();
  await waitFor(() => expect(kind === "send" ? send() : priority()).toBeEnabled());
  let resume!: () => void;
  beforeView.mockImplementationOnce(
    () =>
      new Promise<void>((resolve) => {
        resume = resolve;
      })
  );
  respond.mockImplementationOnce(() =>
    Response.json({ error: "OC_ACTION_CONFLICT" }, { status: 409 })
  );
  fireEvent.click(kind === "send" ? send() : priority());
  await screen.findByText(/发送条件已变化/);
  await waitFor(() => expect(beforeView).toHaveBeenCalledTimes(2));
  expect(send()).toBeDisabled();
  if (kind === "priority") expect(priority()).toBeDisabled();
  expect(posts).toHaveLength(1);
  view.previousDispatchRevision = "offer-2";
  resume();
  await waitFor(() => expect(kind === "send" ? send() : priority()).toBeEnabled());
  expect(posts).toHaveLength(1);
});

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => {
    resolve = done;
  });
  return { promise, resolve };
}

it.each(["send", "priority"])(
  "同绑定 V2 先落地，V1 的迟到 409 必须等 V3 和新队列 %s",
  async (kind) => {
    const { respond, posts, view, beforeView, items, outbox } = fixture({}, kind === "priority");
    await typeDraft();
    await waitFor(() => expect(kind === "send" ? send() : priority()).toBeEnabled());
    const post = deferred<Response>();
    respond.mockReturnValueOnce(post.promise);
    fireEvent.click(kind === "send" ? send() : priority());
    if (kind === "send") items.push(localItem("V2 队列"));
    else items[0].textSummary = "V2 队列";
    fireEvent.click(screen.getByText("刷新状态"));
    await screen.findByText("V2 队列");
    expect(beforeView).toHaveBeenCalledTimes(2);
    const third = deferred<void>();
    beforeView.mockReturnValueOnce(third.promise);
    await act(async () =>
      post.resolve(Response.json({ error: "OC_BINDING_STALE" }, { status: 409 }))
    );
    await screen.findByText(/发送条件已变化/);
    expect(beforeView).toHaveBeenCalledTimes(3);
    expect(send()).toBeDisabled();
    expect(priority()).toBeDisabled();
    view.previousDispatchRevision = "offer-3";
    const queue = deferred<Response>();
    outbox.mockReturnValueOnce(queue.promise);
    await act(async () => third.resolve());
    expect(send()).toBeDisabled();
    expect(priority()).toBeDisabled();
    await act(async () =>
      queue.resolve(Response.json({ sessionId: "s", revision: 1, paused: false, items }))
    );
    await waitFor(() => expect(priority()).toBeEnabled());
    expect(send()).toBeDisabled();
    expect(posts).toHaveLength(1);
  }
);

it.each(["denied", "newRow", "lateError"])("同视图队列轮询乱序 %s", async (scenario) => {
  const intervals = vi.spyOn(globalThis, "setInterval");
  const { outbox, posts, items } = fixture({}, true);
  await typeDraft();
  await waitFor(() => expect(priority()).toBeEnabled());
  const poll = intervals.mock.calls.filter(([, delay]) => delay === 2000).at(-1)?.[0] as () => void;
  const older = deferred<Response>();
  outbox.mockReturnValueOnce(older.promise);
  const saved = Response.json({ sessionId: "s", revision: 1, paused: false, items });
  await act(async () => poll());
  items[0].textSummary = "新的行";
  items[0].rowRevision = "new-row";
  if (scenario === "denied")
    outbox.mockReturnValueOnce(Response.json({ error: "OC_UNAUTHORIZED" }, { status: 403 }));
  await act(async () => poll());
  if (scenario === "denied") expect(send()).toBeDisabled();
  else expect(screen.getByText("新的行")).toBeInTheDocument();
  await act(async () =>
    older.resolve(
      scenario === "lateError" ? Response.json({ error: "OC_READ_BUSY" }, { status: 503 }) : saved
    )
  );
  if (scenario === "denied") {
    expect(send()).toBeDisabled();
    expect(priority()).toBeDisabled();
    expect(posts).toHaveLength(0);
  } else {
    expect(priority()).toBeEnabled();
    fireEvent.click(priority());
    expect(posts[0].headers.get("x-opencode-outbox-row-revision")).toBe("new-row");
    await waitFor(() => expect(priority()).toBeEnabled());
  }
});

it.each(["", "图文消息"])(
  "含附件行显示独立摘要、位置和附件数，确认前核验附件权限 %s",
  async (summary) => {
    const { items, posts, confirm, view } = fixture({}, true);
    items[0].textSummary = summary;
    items[0].attachmentCount = 2;
    await typeDraft();
    await screen.findByText(/本窗有待发/);
    expect(send()).toBeDisabled();
    expect(priority()).toBeDisabled();
    expect(screen.getByTestId("outbox-local-local")).toHaveTextContent("附件 2 个");
    expect(screen.getByTestId("outbox-local-local")).not.toHaveTextContent("发送前被中止");
    expect(priority()).toHaveAccessibleDescription(/附件/);
    fireEvent.click(priority());
    expect(confirm).not.toHaveBeenCalled();
    view.operationDecisions = {
      send: { compatibility: "supported", allowed: true },
      attachments: { compatibility: "supported", allowed: true },
    };
    fireEvent.click(screen.getByText("刷新状态"));
    await waitFor(() => expect(priority()).toBeEnabled());
    confirm.mockReturnValueOnce(false);
    fireEvent.click(priority());
    expect(posts).toHaveLength(0);
    expect(confirm.mock.calls[0][0]).toContain("第1位");
    expect(confirm.mock.calls[0][0]).toContain(summary || "仅附件");
    expect(confirm.mock.calls[0][0]).toContain("附件 2 个");
    fireEvent.click(priority());
    expect(posts).toHaveLength(1);
    expect(posts[0].body.operation).toEqual({
      kind: "prioritize_outbox",
      expectedState: "idle",
      targetActionId: "local",
    });
    await waitFor(() => expect(priority()).toBeEnabled());
  }
);

it.each(["own", "anonymous"])("联合 F1 本窗已有待发 %s 时只允许选择原项", async (owner) => {
  const { posts, confirm, outbox } = fixture({}, owner === "own");
  if (owner === "anonymous") {
    outbox.mockImplementation(() =>
      Response.json({ sessionId: "s", revision: 1, paused: false, items: [], fifoPending: true })
    );
  }
  await typeDraft();
  await waitFor(() => expect(outbox).toHaveBeenCalled());
  await screen.findByText(/本窗有待发/);
  expect(send()).toBeDisabled();
  fireEvent.click(send());
  expect(posts).toEqual([]);
  expect(confirm).not.toHaveBeenCalled();
  if (owner === "own") {
    expect(priority()).toBeEnabled();
    fireEvent.click(priority());
    expect(posts[0].body.operation.targetActionId).toBe("local");
  }
});

it("联合 F1 确认后才有积压时保稿清锚且不重试", async () => {
  const { posts, respond, items } = fixture();
  await typeDraft();
  await waitFor(() => expect(send()).toBeEnabled());
  respond.mockImplementationOnce(() => {
    items.push(localItem("待发"));
    return Response.json({ error: "OC_OUTBOX_PENDING" }, { status: 409 });
  });
  fireEvent.click(send());
  expect(await screen.findByTestId("native-receipt-rejected")).toHaveTextContent("本窗有待发");
  await waitFor(() => expect(priority()).toBeEnabled());
  expect(send()).toBeDisabled();
  expect(screen.getByTestId("native-input")).toHaveValue(draft);
  expect(sessionStorage.getItem("tuvis.opencodeNative.action.s.window.a")).toBeNull();
  expect(posts).toHaveLength(1);
});

it("未携前序修订时意外收到 FIFO 码不能据此清锚", async () => {
  const { respond, posts } = fixture({
    previousDispatchReason: undefined,
    previousDispatchRevision: undefined,
  });
  await typeDraft();
  await waitFor(() => expect(send()).toBeEnabled());
  respond.mockReturnValueOnce(Response.json({ error: "OC_OUTBOX_PENDING" }, { status: 409 }));
  fireEvent.click(send());
  await screen.findByTestId("native-verify");
  expect(send()).toBeDisabled();
  expect(sessionStorage.getItem("tuvis.opencodeNative.action.s.window.a")).toBe(
    posts[0].body.actionId
  );
  expect(posts).toHaveLength(1);
});

it.each([true, false])("失联写门：前序确认期间断开再复联，旧确认无效，队列 %s", async (queued) => {
  const { confirm, result, posts } = fixture({}, queued);
  if (!queued) await typeDraft();
  const button = queued ? priority : send;
  await waitFor(() => expect(button()).toBeEnabled());
  confirm.mockImplementationOnce(() => {
    flushSync(() =>
      result.rerender(
        <OpenCodeNativePanel
          expectedHostId="fixture-host"
          sessionId="s"
          windowIdentity="a"
          windowDetached
        />
      )
    );
    flushSync(() => result.rerender(panel()));
    return true;
  });
  fireEvent.click(button());
  expect(confirm).toHaveBeenCalledOnce();
  expect(posts).toHaveLength(0);
  expect(button()).toBeDisabled();
});

function closedWindow() {
  rememberConfirmedHostId("fixture-host");
  const f = fixture();
  f.result.unmount();
  reload();
  Object.assign(f.view, {
    previousDispatchReason: "previous_dispatch_unverified",
    previousDispatchRevision: undefined,
  });
  f.list.mockImplementation(() =>
    Response.json([
      { actionId: "old", operation: "send", state: "unconfirmed" },
      { actionId: "control", operation: "stop", state: "dispatching" },
      { actionId: "queued", operation: "send", state: "queued" },
      { actionId: "done", operation: "send", state: "confirmed" },
      { actionId: "left", operation: "send", state: "unconfirmed", reasonCode: "user_abandoned" },
    ])
  );
  return { ...f, mounted: render(panel("b")) };
}
it.each(["verify", "abandon"])("原窗离页无锚，手动跨窗 %s 后只明确发送新意图", async (kind) => {
  const { list, review, posts, confirm, view } = closedWindow();
  await typeDraft();
  expect(send()).toBeDisabled();
  expect(list).not.toHaveBeenCalled();
  fireEvent.click(screen.getByTestId("device-review-find"));
  const area = within(screen.getByTestId("device-review"));
  const abandon = await area.findByTestId("device-review-abandon");
  expect(area.getAllByTestId("device-review-verify")).toHaveLength(2);
  expect(review).not.toHaveBeenCalled();
  confirm.mockReturnValueOnce(false);
  fireEvent.click(abandon);
  expect(review).not.toHaveBeenCalled();
  review.mockImplementation((url) => {
    expect(url.search).toBe("");
    if (url.pathname.endsWith("/old"))
      return Response.json(
        { actionId: "old", state: "acknowledged" },
        { headers: { "cache-control": "no-store" } }
      );
    Object.assign(view, {
      previousDispatchReason: "previous_dispatch_waiting",
      previousDispatchRevision: "fresh",
    });
    return Response.json(
      kind === "verify"
        ? { actionId: "old", state: "confirmed" }
        : { actionId: "old", state: "unconfirmed", reasonCode: "user_abandoned" }
    );
  });
  const target = kind === "verify" ? area.getAllByTestId("device-review-verify")[0] : abandon;
  fireEvent.click(target);
  fireEvent.click(target);
  await waitFor(() => expect(send()).toBeEnabled());
  expect(review.mock.calls.map(([u]) => u.pathname.split("/actions/")[1])).toEqual(
    kind === "verify" ? ["old/verify"] : ["old", "old/abandon-unconfirmed"]
  );
  expect(posts).toHaveLength(0);
  expect(screen.getByTestId("native-input")).toHaveValue(draft);
  confirm.mockReturnValueOnce(false);
  fireEvent.click(send());
  expect(posts).toHaveLength(0);
  fireEvent.click(send());
  expect(posts).toHaveLength(1);
  expect(posts[0].headers.get(header)).toBe("fresh");
  expect(posts[0].body).toMatchObject({ bindingToken: "binding-b", operation: { text: draft } });
  await waitFor(() => expect(screen.getByTestId("native-input")).toHaveValue(""));
});

it("W1 实际发送后失联，清空本地记录重挂 W2 只能手动核对该号", async () => {
  rememberConfirmedHostId("fixture-host");
  const { posts, respond, view, list, review } = fixture();
  await typeDraft();
  await waitFor(() => expect(send()).toBeEnabled());
  respond.mockRejectedValueOnce(Error("offline"));
  fireEvent.click(send());
  await screen.findByTestId("native-verify");
  const actionId = posts[0].body.actionId;
  reload();
  resetSendAnchorMemoryForTests();
  sessionStorage.clear();
  Object.assign(view, {
    previousDispatchReason: "previous_dispatch_unverified",
    previousDispatchRevision: undefined,
  });
  list.mockImplementation(() =>
    Response.json([{ actionId, state: "acknowledged", operation: "send" }])
  );
  render(panel("b"));
  await typeDraft();
  expect(send()).toBeDisabled();
  expect(list).not.toHaveBeenCalled();
  expect(screen.queryByTestId("native-verify")).toBeNull();
  fireEvent.click(screen.getByTestId("device-review-find"));
  fireEvent.click(await screen.findByTestId("device-review-verify"));
  await waitFor(() => expect(screen.getByTestId("device-review-abandon")).toBeEnabled());
  expect(review.mock.calls.at(-1)?.[0].pathname).toContain("/" + actionId + "/verify");
  expect(send()).toBeDisabled();
  expect(posts).toHaveLength(1);
});

it.each(["404", "wrong", "changed", "late"])("放弃前重读 %s 不得写或解锁", async (mode) => {
  const { mounted, review, posts } = closedWindow();
  await typeDraft();
  fireEvent.click(screen.getByTestId("device-review-find"));
  const abandon = await screen.findByTestId("device-review-abandon");
  let finish!: (value: Response) => void;
  review.mockImplementationOnce(
    () =>
      new Promise<Response>((resolve) => {
        finish = resolve;
      })
  );
  fireEvent.click(abandon);
  if (mode === "late") {
    mounted.rerender(panel("c"));
    await typeDraft();
  }
  await act(async () =>
    finish(
      Response.json(
        {
          actionId: mode === "wrong" ? "other" : "old",
          state: mode === "changed" ? "dispatching" : "unconfirmed",
        },
        { status: mode === "404" ? 404 : 200, headers: { "cache-control": "no-store" } }
      )
    )
  );
  expect(review).toHaveBeenCalledTimes(1);
  expect(posts).toHaveLength(0);
  expect(send()).toBeDisabled();
  expect(screen.getByTestId("native-input")).toHaveValue(draft);
  if (mode === "changed" || mode === "late")
    expect(screen.queryByTestId("device-review-abandon")).toBeNull();
});

it.each(["readActionList", "verifyAction"])("缺少 %s 权限不展示跨窗核对", async (key) => {
  rememberConfirmedHostId("fixture-host");
  const { list } = fixture({
    previousDispatchReason: "previous_dispatch_unverified",
    previousDispatchRevision: undefined,
    readCapabilities: { readActionList: true, verifyAction: true, readOutbox: true, [key]: false },
  });
  await typeDraft();
  expect(screen.queryByTestId("device-review")).toBeNull();
  expect(list).not.toHaveBeenCalled();
});
