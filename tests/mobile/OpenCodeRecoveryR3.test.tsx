import { advancePairingEpoch, resetPairingEpochForTests } from "@/mobile/pairing-epoch";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import Panel, { resetSendAnchorMemoryForTests } from "@/mobile/OpenCodeNativePanel";
import { readActionAnchors, resetActionAnchorMemoryForTests } from "@/mobile/opencodeActionAnchors";
import { resetQueueControlMemoryForTests } from "@/mobile/OpenCodeNativeQueue";
import { MockEventSource } from "./eventSourceMock";

const sessionId = "ses_a+b";
const bindingToken = "fake-binding-secret";
const sendKey = "tuvis.opencodeNative.action.ses_a+b.window.a";
const permission = {
  kind: "permission",
  id: "perm-1",
  title: "审批请求",
  decisions: ["once", "reject"],
  context_token: "secret-context",
};
const form = {
  kind: "form",
  id: "form-1",
  title: "问题",
  context_token: "secret-context",
  state: "unknown",
  fields: [
    { key: "q1", title: "答案", required: true, kind: { kind: "text", custom: true, options: [] } },
  ],
};
const operations = [
  "send",
  "set_agent",
  "stop_session",
  "permission_once",
  "permission_reject",
  "answer_group",
  "retract",
  "rebind_outbox",
  "attachments",
];
const base = {
  sessionId,
  bindingToken,
  revision: 1,
  routeVersion: 1,
  capabilityRevision: "secret-cap",
  complete: true,
  readCapabilities: { readAgents: true, readActionList: true, readOutbox: true },
  capabilities: Object.fromEntries(
    operations.map((key) => [key, { allowed: true, evidence: "contract", reasonCode: null }])
  ),
  operationDecisions: Object.fromEntries(
    operations.map((key) => [key, { compatibility: "supported", allowed: true, reasonCode: null }])
  ),
  messages: [],
  pending: [],
  inbox: [],
  runtimeState: "ready",
  files: {},
  route: "opencode_native",
  routeReasonCode: null,
};
const queued = {
  actionId: "queued",
  owner: "tuvis",
  state: "queued",
  textSummary: "摘要",
  attachmentCount: 0,
  rowRevision: "secret-row",
};
let view: Record<string, unknown>, items: unknown[], rows: unknown[];
let posts: { actionId: string; operation: { kind: string } }[],
  archive: RequestInit[],
  reviews: unknown[],
  verify: (id: string) => Response,
  abandon: (id: string) => Response;
const reset = () => {
  cleanup();
  resetSendAnchorMemoryForTests();
  resetActionAnchorMemoryForTests();
  resetQueueControlMemoryForTests();
  MockEventSource.reset();
};
const mount = (id = "a") => render(<Panel sessionId={sessionId} windowIdentity={id} />);
const click = async (id: string) => fireEvent.click(await screen.findByTestId(id));
const draft = async (text: string) =>
  fireEvent.change(await screen.findByTestId("native-input"), { target: { value: text } });
beforeEach(() => {
  sessionStorage.clear();
  reset();
  vi.stubGlobal("EventSource", MockEventSource);
  vi.spyOn(window, "confirm").mockReturnValue(true);
  posts = [];
  archive = [];
  reviews = [];
  view = { ...base };
  items = [];
  rows = [];
  verify = (id) => Response.json({ actionId: id, state: "not_sent", reasonCode: null });
  abandon = (id) =>
    Response.json({ actionId: id, state: "not_sent", reasonCode: "user_abandoned" });
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init: RequestInit = {}) => {
      const url = new URL(String(input), "http://localhost");
      const path = url.pathname;
      const id = path.split("/").at(-2)!;
      if (path.endsWith("/view")) return Response.json(view);
      if (path.endsWith("/agents"))
        return Response.json({
          current: "build",
          options: [
            { id: "build", name: "Build" },
            { id: "plan", name: "Plan" },
          ],
        });
      if (path.endsWith("/outbox"))
        return Response.json({ sessionId, revision: 1, paused: false, items });
      if (path.endsWith("/revoked-archive")) {
        archive.push({ ...init, referrer: url.search });
        const next = reviews.shift();
        if (next instanceof Error) throw next;
        return next instanceof Response ? next : Response.json(next ?? { status: "none" });
      }
      if (path.endsWith("/verify")) return verify(id);
      if (path.endsWith("/abandon-unconfirmed")) return abandon(id);
      if (path.endsWith("/actions") && init.method === "POST") {
        const body = JSON.parse(String(init.body));
        posts.push(body);
        if (posts.length === 1) throw Error("lost receipt");
        return Response.json({ actionId: body.actionId, state: "settled" });
      }
      if (path.endsWith("/actions")) return Response.json(rows);
      return Response.json({
        actionId: path.split("/").at(-1),
        state: "not_sent",
        reasonCode: null,
      });
    })
  );
});
afterEach(() => {
  reset();
  sessionStorage.clear();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

it("原窗阻断时主动核对匿名修订，取消零写，失败不可重投，成功只刷新", async () => {
  view.previousDispatchReason = "previous_dispatch_owner_required";
  const offer = { status: "unknown", revision: "secret-archive" };
  reviews = [
    offer,
    offer,
    Error("disconnect"),
    offer,
    { archived: true },
    { status: "owner_required" },
  ];
  mount();
  await draft("本地草稿");
  expect(archive).toHaveLength(0);
  await click("oc-archive-review");
  await click("oc-archive-cancel");
  expect(archive).toHaveLength(1);
  await click("oc-archive-review");
  await click("oc-archive-confirm");
  await screen.findByTestId("oc-archive-failed");
  expect(screen.queryByTestId("oc-archive-confirm")).toBeNull();
  expect(archive).toHaveLength(3);
  await click("oc-archive-review");
  await click("oc-archive-confirm");
  await screen.findByTestId("oc-archive-owner_required");
  expect(archive).toHaveLength(6);
  for (const request of archive) {
    expect(new URLSearchParams(request.referrer).get("session_id")).toBe(sessionId);
    expect(new URLSearchParams(request.referrer).get("windowIdentity")).toBe("a");
    const headers = new Headers(request.headers);
    expect(headers.get("x-opencode-expected-binding")).toBe(bindingToken);
    expect(headers.has("x-opencode-previous-dispatch-revision")).toBe(false);
    if (request.method === "POST")
      expect(JSON.parse(String(request.body))).toEqual({ revision: offer.revision });
  }
  expect(archive.filter((x) => x.method === "POST")).toHaveLength(2);
  expect(posts).toEqual([]);
  expect(screen.getByTestId("native-input")).toHaveValue("本地草稿");
  expect(JSON.stringify(sessionStorage)).not.toMatch(/secret|本地草稿/);
});
it.each(["none", "review_required", "desktop_required", "owner_required"])(
  "匿名只读状态 %s 不发起归档",
  async (status) => {
    view.pending = [permission];
    reviews = [{ status }];
    mount();
    await click("oc-archive-review");
    await screen.findByTestId("oc-archive-" + status);
    expect(screen.queryByTestId("oc-archive-confirm")).toBeNull();
    expect(archive).toHaveLength(1);
  }
);
it("新的原窗或刷新不会沿用旧确认", async () => {
  view.pending = [permission];
  reviews = [{ status: "unsent", revision: "once" }];
  const mounted = mount();
  await click("oc-archive-review");
  await screen.findByTestId("oc-archive-confirm");
  mounted.rerender(<Panel sessionId={sessionId} windowIdentity="b" />);
  await screen.findAllByTestId("native-decision");
  expect(screen.queryByTestId("oc-archive-confirm")).toBeNull();
  reset();
  mount();
  await screen.findByTestId("oc-archive-review");
  expect(screen.queryByTestId("oc-archive-confirm")).toBeNull();
  expect(archive).toHaveLength(1);
});
it("仅迁移同一已知绑定的旧表单 ID，键和值均不含令牌、草稿或修订", async () => {
  const legacy = "tuvis.opencodeNative.formIds." + sessionId;
  sessionStorage.setItem(legacy, JSON.stringify(["unowned"]));
  sessionStorage.setItem(legacy + "." + bindingToken, JSON.stringify(["form-old"]));
  sessionStorage.setItem("other", "keep");
  view.pending = [form];
  mount();
  await screen.findByTestId("opencode-q-text");
  await draft("草稿机密");
  await waitFor(() => expect(sessionStorage.getItem(legacy + "." + bindingToken)).toBeNull());
  expect(sessionStorage.getItem(legacy)).toBe('["unowned"]');
  expect(sessionStorage.getItem("other")).toBe("keep");
  expect(Object.values(sessionStorage)).toContain('["form-old","form-1"]');
  expect(JSON.stringify(sessionStorage)).not.toMatch(/secret|草稿机密/);
});
it.each([403, 503, 404])("send 写后失联跨刷新，自动和手动错 ID 不清锁，放弃 %s", async (status) => {
  mount();
  await draft("原消息");
  await click("native-send");
  await screen.findByTestId("native-receipt-unconfirmed");
  const id = posts[0].actionId;
  reset();
  verify = () => Response.json({ actionId: "wrong", state: "confirmed" });
  mount();
  await draft("新草稿");
  await waitFor(() =>
    expect(vi.mocked(fetch).mock.calls.some(([u]) => String(u).includes("/verify"))).toBe(true)
  );
  expect(sessionStorage.getItem(sendKey)).toBe(id);
  await click("native-recovery-verify");
  await screen.findByTestId("native-verify-failed");
  expect(screen.getByTestId("native-send")).toBeDisabled();
  abandon = () =>
    Response.json({ error: status === 404 ? "OC_ACTION_NOT_FOUND" : "denied" }, { status });
  await click("native-abandon");
  if (status !== 404) {
    await screen.findByTestId("native-abandon-error");
    expect(sessionStorage.getItem(sendKey)).toBe(id);
    abandon = () =>
      Response.json({ actionId: id, state: "unconfirmed", reasonCode: "user_abandoned" });
    await click("native-abandon");
  }
  await waitFor(() => expect(screen.getByTestId("native-send")).toBeEnabled());
  expect(sessionStorage.getItem(sendKey)).toBeNull();
  expect(screen.getByTestId("native-input")).toHaveValue("新草稿");
  await click("native-send");
  await waitFor(() => expect(posts).toHaveLength(2));
});
it("原设备已明确放弃的未决发送重读后可发新意图", async () => {
  sessionStorage.setItem(sendKey, "old");
  verify = (actionId) =>
    Response.json({ actionId, state: "unconfirmed", reasonCode: "user_abandoned" });
  mount();
  await draft("新消息");
  await waitFor(() => expect(screen.getByTestId("native-send")).toBeEnabled());
  expect(sessionStorage.getItem(sendKey)).toBeNull();
  expect(posts).toEqual([]);
});
it("服务端独有的历史 promote 只核对，不能插队", async () => {
  rows = [{ actionId: "historic", operation: "promote_inbox", state: "unconfirmed" }];
  mount();
  await screen.findByTestId("native-action-anchor");
  expect(screen.queryByTestId("native-inbox-promote")).toBeNull();
  verify = (actionId) => Response.json({ actionId, state: "settled" });
  await click("native-action-verify");
  await waitFor(() => expect(screen.queryByTestId("native-action-anchor")).toBeNull());
  await draft("新意图");
  await click("native-send");
  expect(posts.map((p) => p.operation.kind)).toEqual(["send"]);
});
it("队列缺完整正文不准用摘要重编，附件和手动保护行不能重绑", async () => {
  items = [
    queued,
    { ...queued, actionId: "mixed", text: "完整正文", attachmentCount: 2 },
    {
      ...queued,
      actionId: "protected",
      text: "完整正文",
      reasonCode: "previous_dispatch_manual_only",
    },
  ];
  mount();
  await screen.findByTestId("outbox-local-mixed");
  expect(screen.queryByTestId("outbox-reedit-queued")).toBeNull();
  expect(screen.queryByTestId("outbox-rebind-mixed")).toBeNull();
  expect(screen.queryByTestId("outbox-rebind-protected")).toBeNull();
  vi.mocked(window.confirm).mockReturnValue(false);
  await click("outbox-reedit-mixed");
  expect(window.confirm).toHaveBeenCalledWith(expect.stringContaining("2"));
  await click("outbox-retract-mixed");
  expect(window.confirm).toHaveBeenCalledTimes(2);
  expect(posts).toEqual([]);
});
it.each(["set_agent", "stop_session", "decide", "answer", "retract"])(
  "%s 实际提交失联，F5 保留同窗锁，放弃原预留后可提交新意图",
  async (kind) => {
    if (kind === "decide") view.pending = [permission];
    if (kind === "answer") view.pending = [form];
    if (kind === "stop_session") view.runtimeState = "running";
    if (kind === "retract")
      view.inbox = [
        {
          id: "msg",
          delivery: "queue",
          text: "本地",
          objectRevision: "original",
          attachmentCount: 0,
        },
      ];
    async function actionButton() {
      if (kind === "decide") return (await screen.findAllByTestId("native-decision"))[0];
      if (kind === "answer") {
        fireEvent.change(await screen.findByTestId("opencode-q-text"), {
          target: { value: "答案机密" },
        });
        return screen.findByTestId("opencode-q-submit");
      }
      if (kind === "set_agent") {
        fireEvent.change(await screen.findByTestId("native-mode-select"), {
          target: { value: "plan" },
        });
        return screen.findByTestId("native-mode-switch");
      }
      if (kind === "retract") {
        const toggle = await screen.findByTestId("native-inbox-toggle");
        if (toggle.getAttribute("aria-expanded") !== "true") fireEvent.click(toggle);
        return screen.findByTestId("native-inbox-retract");
      }
      return screen.findByTestId("native-stop");
    }
    mount();
    const first = await actionButton();
    await waitFor(() => expect(first).toBeEnabled());
    fireEvent.click(first);
    await waitFor(() => expect(posts).toHaveLength(1));
    const id = posts[0].actionId;
    expect(readActionAnchors(sessionId).map((a) => a.actionId)).toContain(id);
    expect(JSON.stringify(sessionStorage)).not.toContain("答案机密");
    reset();
    mount();
    const row = await screen.findByTestId("native-action-anchor");
    const next = kind === "retract" ? null : await actionButton();
    if (next) expect(next).toBeDisabled();
    else {
      const toggle = await screen.findByTestId("native-inbox-toggle");
      if (toggle.getAttribute("aria-expanded") !== "true") fireEvent.click(toggle);
      await screen.findByTestId("native-inbox-retract-blocked");
    }
    verify = () => Response.json({ actionId: "other", state: "settled" });
    fireEvent.click(within(row).getByTestId("native-action-verify"));
    await screen.findByTestId("native-action-verify-note");
    if (next) expect(next).toBeDisabled();
    fireEvent.click(within(row).getByTestId("native-action-abandon"));
    await waitFor(() => expect(screen.queryByTestId("native-action-anchor")).toBeNull());
    const enabled = await actionButton();
    await waitFor(() => expect(enabled).toBeEnabled());
    fireEvent.click(enabled);
    await waitFor(() => expect(posts).toHaveLength(2));
    expect(posts[1].actionId).not.toBe(id);
    expect(posts[1].operation.kind).toBe(kind);
  }
);

it("立即发送双行失联跨刷新，核对目标、错 ID、403、503 均不清控制锚，原动作收敛后只发新项", async () => {
  view.runtimeState = "idle";
  items = [{ ...queued, text: "完整原文" }];
  mount();
  await click("outbox-prioritize-queued");
  await screen.findByTestId("outbox-unknown");
  expect(posts[0].operation.kind).toBe("prioritize_outbox");
  const ctrl = posts[0].actionId;
  const key = "tuvis.opencodeNative.outboxControl." + sessionId + ".window.a";
  expect(sessionStorage.getItem(key)).toBe(ctrl);
  reset();
  items = [
    { ...queued, owner: "native", state: "unconfirmed" },
    { ...queued, actionId: "next", text: "下一条" },
  ];
  mount();
  await screen.findByTestId("outbox-unknown");
  const next = await screen.findByTestId("outbox-prioritize-next");
  expect(next).toBeDisabled();
  verify = (actionId) => Response.json({ actionId, state: "confirmed" });
  await click("outbox-verify-queued");
  const abandonButton = screen.getByTestId("outbox-abandon-verification");
  await waitFor(() => expect(abandonButton).toBeEnabled());
  for (const failure of [
    Response.json({ actionId: "wrong", state: "settled" }),
    new Response(null, { status: 403 }),
    new Response(null, { status: 503 }),
    new Response(null, { status: 404 }),
  ]) {
    abandon = () => failure;
    fireEvent.click(abandonButton);
    await waitFor(() => expect(abandonButton).toBeEnabled());
    expect(next).toBeDisabled();
    expect(sessionStorage.getItem(key)).toBe(ctrl);
  }
  verify = (actionId) =>
    Response.json({ actionId, state: "unconfirmed", reasonCode: "user_abandoned" });
  fireEvent.click(within(screen.getByTestId("outbox-unknown")).getAllByRole("button")[0]);
  await waitFor(() => expect(next).toBeEnabled());
  expect(sessionStorage.getItem(key)).toBeNull();
  fireEvent.click(next);
  await waitFor(() => expect(posts).toHaveLength(2));
  expect(posts[1].operation).toMatchObject({ kind: "prioritize_outbox", targetActionId: "next" });
});
it.each(["OC_ROUTE_WINDOW_MISMATCH", "OC_ATTACHMENT_REFUSED"])(
  "永久阻断 %s 不能立即发，仅提供原窗可用的恢复操作",
  async (reasonCode) => {
    view.runtimeState = "idle";
    items = [{ ...queued, text: "完整原文", reasonCode, attachmentCount: 1 }];
    mount();
    await screen.findByTestId("outbox-local-queued");
    expect(screen.queryByTestId("outbox-prioritize-queued")).toBeNull();
    expect(screen.getByTestId("outbox-retract-queued")).toBeEnabled();
    expect(posts).toHaveLength(0);
  }
);
it("重编图文仅经显式确认取回完整文字，等待时编辑保留新版草稿", async () => {
  items = [{ ...queued, text: "完整原文", attachmentCount: 2 }];
  mount();
  await screen.findByTestId("outbox-reedit-queued");
  const real = globalThis.fetch;
  let release: () => void = () => {};
  const delayed = new Promise<void>((resolve) => {
    release = resolve;
  });
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      if (init?.body && String(input).includes("/actions?")) {
        const body = JSON.parse(String(init.body));
        posts.push(body);
        await delayed;
        return Response.json({ actionId: body.actionId, state: "settled" });
      }
      return real(input, init);
    })
  );
  await click("outbox-reedit-queued");
  await draft("新草稿");
  release();
  await screen.findByTestId("native-reedit-notice");
  expect(screen.getByTestId("native-input")).toHaveValue("新草稿");
  await click("outbox-reedit-queued");
  await waitFor(() => expect(screen.getByTestId("native-input")).toHaveValue("完整原文"));
  expect(posts.map((p) => p.operation.kind)).toEqual(["retract_outbox", "retract_outbox"]);
});
it.each([
  { status: "unknown" },
  { status: "unsent", revision: " " },
  { status: "unknown", revision: "opaque", actionId: "other" },
  { status: "other" },
])("未知或过量返回只提示重新核对，不泄露标识 %j", async (value) => {
  view.pending = [permission];
  reviews = [value];
  mount();
  await click("oc-archive-review");
  await screen.findByTestId("oc-archive-failed");
  expect(screen.queryByTestId("oc-archive-confirm")).toBeNull();
  expect(archive).toHaveLength(1);
});
it("待办仍在且会话健康时可手动核对，但空闲无阻断时不展示无关警告、不探测", async () => {
  mount();
  await screen.findByTestId("native-input");
  expect(screen.queryByTestId("oc-archive-review")).toBeNull();
  expect(archive).toEqual([]);
});

it.each(["复联", "重新配对"])(
  "失联代次：%s旧读不授归档，已打开确认撤销，原窗受阻新读可再次主动核对",
  async (kind) => {
    const panel = (detached = false) => (
      <Panel sessionId={sessionId} windowIdentity="a" windowDetached={detached} />
    );
    const mounted = render(panel());
    const invalidate = () => {
      if (kind === "复联") {
        mounted.rerender(panel(true));
        mounted.rerender(panel());
      } else act(() => advancePairingEpoch());
    };
    try {
      await draft("测试稿");
      await waitFor(() => expect(screen.getByTestId("native-send")).toBeEnabled());
      expect(screen.queryByTestId("oc-archive-review")).toBeNull();
      invalidate();
      expect(screen.getByTestId("native-send")).toBeDisabled();
      expect(screen.queryByTestId("oc-archive-review")).toBeNull();
      expect(screen.queryByTestId("oc-archive-desktop")).toBeNull();
      expect(archive).toHaveLength(0);
      await click("native-messages-retry");
      await waitFor(() => expect(screen.getByTestId("native-send")).toBeEnabled());
      expect(screen.queryByTestId("oc-archive-review")).toBeNull();
      view.inbox = [
        {
          id: "revoked",
          text: "已有未决项",
          delivery: "queue",
          attachmentCount: 0,
          retractBlock: "revoked_pending",
          objectRevision: "obj",
        },
      ];
      view.revision = 2;
      act(() => MockEventSource.latest().emit("revision", "2"));
      reviews = [
        { status: "unsent", revision: "one" },
        { status: "unsent", revision: "two" },
      ];
      await click("oc-archive-review");
      const old = await screen.findByTestId("oc-archive-confirm");
      invalidate();
      expect(screen.queryByTestId("oc-archive-review")).toBeNull();
      expect(screen.queryByTestId("oc-archive-confirm")).toBeNull();
      expect(screen.getByTestId("oc-archive-desktop")).toBeVisible();
      fireEvent.click(old);
      expect(archive).toHaveLength(1);
      await click("native-messages-retry");
      await screen.findByTestId("oc-archive-review");
      expect(screen.queryByTestId("oc-archive-confirm")).toBeNull();
      expect(archive).toHaveLength(1);
      await click("oc-archive-review");
      await screen.findByTestId("oc-archive-confirm");
      expect(archive).toHaveLength(2);
      expect(archive.some((request) => request.method === "POST")).toBe(false);
    } finally {
      mounted.unmount();
      resetPairingEpochForTests();
    }
  }
);

it("前序有效设备与失效设备项可并存，刷新下一组必须重新点击核对", async () => {
  view.previousDispatchReason = "previous_dispatch_owner_required";
  const first = { status: "unknown", revision: "one" },
    second = { status: "unsent", revision: "two" };
  reviews = [first, { archived: true }, second, second];
  mount();
  await click("oc-archive-review");
  expect(screen.getByTestId("previous-dispatch")).toBeVisible();
  await click("oc-archive-confirm");
  await screen.findByTestId("oc-archive-more");
  expect(screen.queryByTestId("oc-archive-confirm")).toBeNull();
  expect(archive).toHaveLength(3);
  await click("oc-archive-review");
  await screen.findByTestId("oc-archive-confirm");
  expect(archive.filter((r) => r.method === "POST")).toHaveLength(1);
});
it("原窗无凭据时只指引桌面，不能匿名写", async () => {
  view.bindingToken = null;
  view.bindingRequired = true;
  view.pending = [permission];
  mount();
  await screen.findByTestId("oc-archive-desktop");
  expect(screen.queryByTestId("oc-archive-review")).toBeNull();
  expect(archive).toEqual([]);
});
it("旧服务器的异端遗留项目即使误带可取稿也不能显示内容、动作标识或可写控件", async () => {
  const original = globalThis.fetch;
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      if (String(input).includes("/outbox"))
        return Response.json({
          sessionId,
          revision: 1,
          paused: false,
          items: [],
          legacyItems: [
            {
              ...queued,
              textSummary: "other-content",
              actionId: "other-device-id",
              isOwner: false,
              ownerRevoked: true,
              canWithdrawToDraft: true,
              canArchiveRevoked: true,
            },
          ],
        });
      return original(input, init);
    })
  );
  mount();
  await screen.findByTestId("native-legacy-outbox");
  expect(document.body.innerHTML).not.toMatch(/other-content|other-device-id/);
  expect(within(screen.getByTestId("native-legacy-outbox")).queryByRole("button")).toBeNull();
  expect(posts).toEqual([]);
});

it.each(["verify", "abandon"])(
  "队列 %s 同步恢复同 ID 发送锚，保留其他窗口锁和新稿",
  async (method) => {
    const id = "original";
    sessionStorage.setItem(sendKey, id);
    sessionStorage.setItem(sendKey.slice(0, -1) + "b", "other");
    items = [{ ...queued, owner: "native", state: "unconfirmed", actionId: id }];
    verify = (actionId) => Response.json({ actionId, state: "unconfirmed" });
    mount();
    await draft("新消息");
    await screen.findByTestId("native-receipt-unconfirmed");
    verify = (actionId) => Response.json({ actionId, state: "confirmed" });
    abandon = (actionId) =>
      Response.json({ actionId, state: "unconfirmed", reasonCode: "user_abandoned" });
    await click("outbox-" + method + "-" + id);
    await waitFor(() => expect(screen.getByTestId("native-send")).toBeEnabled());
    expect(sessionStorage.getItem(sendKey)).toBeNull();
    expect(sessionStorage.getItem(sendKey.slice(0, -1) + "b")).toBe("other");
    expect(screen.getByTestId("native-input")).toHaveValue("新消息");
    expect(posts).toEqual([]);
  }
);
it("旧无窗待发项取稿响应指向其他动作时保留原锁和新稿", async () => {
  const key = "tuvis.opencodeNative.outboxControl." + sessionId + ".window.a";
  sessionStorage.setItem(key, "other");
  const original = globalThis.fetch;
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      if (String(input).endsWith("/withdraw-legacy"))
        return Response.json({
          actionId: "other",
          state: "not_sent",
          reasonCode: "outbox_retracted",
          draftText: "错误正文",
        });
      if (String(input).includes("/outbox"))
        return Response.json({
          sessionId,
          revision: 1,
          paused: false,
          items: [],
          legacyItems: [
            { ...queued, isOwner: true, ownerRevoked: false, canWithdrawToDraft: true },
          ],
        });
      return original(input, init);
    })
  );
  mount();
  await draft("新稿");
  await click("outbox-legacy-withdraw-queued");
  await screen.findByTestId("outbox-legacy-error");
  expect(screen.getByTestId("native-input")).toHaveValue("新稿");
  expect(sessionStorage.getItem(key)).toBe("other");
});

it("无法读取模式列表时，仍能核对本人在飞的模式切换", async () => {
  view.readCapabilities = { readActionList: true };
  rows = [{ actionId: "old-mode", operation: "set_agent", state: "dispatching" }];
  mount();
  const row = await screen.findByTestId("native-action-anchor");
  expect(within(row).getByTestId("native-action-inflight")).toBeVisible();
  verify = (actionId) => Response.json({ actionId, state: "settled" });
  await click("native-action-verify");
  await waitFor(() => expect(screen.queryByTestId("native-action-anchor")).toBeNull());
  expect(posts).toEqual([]);
});
it("原设备无窗历史在飞项可按原 ID 核对，不允许取稿或当作未发放弃", async () => {
  const original = globalThis.fetch;
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      if (String(input).includes("/outbox"))
        return Response.json({
          sessionId,
          revision: 1,
          paused: false,
          items: [],
          legacyItems: [
            {
              ...queued,
              state: "dispatching",
              isOwner: true,
              ownerRevoked: false,
              canWithdrawToDraft: false,
            },
          ],
        });
      return original(input, init);
    })
  );
  mount();
  const row = await screen.findByTestId("outbox-legacy-queued");
  expect(within(row).getAllByRole("button")).toHaveLength(1);
  await click("outbox-legacy-verify-queued");
  expect(vi.mocked(fetch).mock.calls.some(([u]) => String(u).endsWith("/queued/verify"))).toBe(
    true
  );
  expect(posts).toEqual([]);
});

// T09b2 复审。复用真实 Panel 入口和 F5 内存清理。
const controlKey = "tuvis.opencodeNative.outboxControl." + sessionId + ".window.a";
async function controlVerify() {
  const currentButton = () =>
    within(screen.getByTestId("outbox-unknown")).getAllByRole("button")[0];
  // 恢复锚可早于首个投影显示。投影落地会重挂队列；不能缓存旧 DOM 按钮。
  // 原窗失联时首轮读取结束也会撤下 loading，不要求一定取得 outbox 读权。
  await waitFor(() => {
    expect(screen.queryByTestId("native-loading")).toBeNull();
    expect(currentButton()).toBeEnabled();
  });
  const button = currentButton();
  expect(button).toBeEnabled();
  fireEvent.click(button);
}
async function restoreStop() {
  view.runtimeState = "running";
  mount();
  await click("native-stop");
  await waitFor(() => expect(posts).toHaveLength(1));
  const id = posts[0].actionId;
  reset();
  rows = [{ actionId: id, operation: "stop_session", state: "dispatching" }];
  mount();
  await screen.findByTestId("native-action-anchor");
  await screen.findByTestId("native-stop");
  await waitFor(() => expect(screen.queryByTestId("native-action-abandon")).toBeNull());
  expect(screen.getByTestId("native-stop")).toBeDisabled();
  return id;
}
it("F1 刷新 stop 在飞转未知后可放弃，随后提交新请求", async () => {
  const id = await restoreStop();
  verify = (actionId) => Response.json({ actionId, state: "unconfirmed", runtimeDead: true });
  abandon = (actionId) =>
    Response.json({ actionId, state: "unconfirmed", reasonCode: "user_abandoned" });
  await click("native-action-verify");
  await screen.findByTestId("native-action-verify-note");
  await click("native-action-abandon");
  await waitFor(() => expect(screen.getByTestId("native-stop")).toBeEnabled());
  expect(readActionAnchors(sessionId)).toEqual([]);
  await click("native-stop");
  await waitFor(() => expect(posts).toHaveLength(2));
  expect(posts[1].actionId).not.toBe(id);
});
it("F1 清单和本地同时有立即发送双行，控制仅一个入口，目标单独核对", async () => {
  view.runtimeState = "idle";
  items = [{ ...queued, text: "旧消息" }];
  mount();
  await click("outbox-prioritize-queued");
  await screen.findByTestId("outbox-unknown");
  const id = posts[0].actionId;
  reset();
  items = [
    { ...queued, state: "unconfirmed", owner: "native" },
    { ...queued, text: "新消息", actionId: "next" },
  ];
  rows = [
    { actionId: id, operation: "prioritize_outbox", state: "unconfirmed" },
    { actionId: "queued", operation: "send", state: "unconfirmed" },
  ];
  mount();
  const next = await screen.findByTestId("outbox-prioritize-next");
  await screen.findByTestId("outbox-unknown");
  await screen.findAllByTestId("native-action-anchor");
  expect(next).toBeDisabled();
  expect(screen.getAllByTestId("native-action-anchor").map((el) => el.dataset.actionId)).toEqual([
    "queued",
  ]);
  verify = (actionId) => Response.json({ actionId, state: "confirmed" });
  await controlVerify();
  await waitFor(() => expect(next).toBeEnabled());
  expect(sessionStorage.getItem(controlKey)).toBeNull();
  expect(screen.getAllByTestId("native-action-anchor").map((el) => el.dataset.actionId)).toEqual([
    "queued",
  ]);
  await click("native-action-verify");
  await waitFor(() => expect(screen.queryByTestId("native-action-anchor")).toBeNull());
  expect(posts).toHaveLength(1);
});
it("F1 服务清单独有在飞模式，有模式列表时同一行驱动核对和锁", async () => {
  rows = [{ actionId: "agent", operation: "set_agent", state: "dispatching" }];
  mount();
  fireEvent.change(await screen.findByTestId("native-mode-select"), { target: { value: "plan" } });
  await screen.findByTestId("native-mode-inflight");
  const button = screen.getByTestId("native-mode-switch");
  expect(button).toBeDisabled();
  verify = (actionId) => Response.json({ actionId, state: "unconfirmed" });
  await click("native-mode-blocked-verify");
  await screen.findByTestId("native-action-verify-note");
  expect(button).toBeDisabled();
  await click("native-mode-blocked-abandon");
  await waitFor(() => expect(button).toBeEnabled());
  expect(posts).toEqual([]);
});
it.each(["409", "noOutbox"])(
  "F1 原窗失联 %s 仍可在原窗口核对控制锁，禁读队列和新投递",
  async (mode) => {
    sessionStorage.setItem(controlKey, "control");
    sessionStorage.setItem(controlKey.slice(0, -1) + "b", "other");
    view.readCapabilities = { readOutbox: false };
    view.bindingToken = null;
    if (mode === "409") {
      const original = globalThis.fetch;
      vi.stubGlobal(
        "fetch",
        vi.fn(async (input: RequestInfo | URL, init?: RequestInit) =>
          String(input).includes("/view")
            ? Response.json({ error: "OC_BINDING_STALE" }, { status: 409 })
            : original(input, init)
        )
      );
    }
    mount();
    await screen.findByTestId("outbox-unknown");
    if (mode === "noOutbox") {
      await draft("无绑定时不可派发");
      expect(screen.getByTestId("native-send")).toBeDisabled();
    }
    verify = (actionId) => Response.json({ actionId, state: "unconfirmed" });
    await controlVerify();
    await waitFor(() => expect(screen.getByTestId("outbox-abandon-verification")).toBeEnabled());
    await click("outbox-abandon-verification");
    await waitFor(() => expect(sessionStorage.getItem(controlKey)).toBeNull());
    expect(sessionStorage.getItem(controlKey.slice(0, -1) + "b")).toBe("other");
    expect(vi.mocked(fetch).mock.calls.some(([u]) => String(u).includes("/outbox"))).toBe(false);
    expect(posts).toEqual([]);
  }
);
it("F1 清单独有旧 promote 的 user_abandoned 清行且不同步复活", async () => {
  rows = [{ actionId: "history", operation: "promote_inbox", state: "unconfirmed" }];
  verify = (actionId) =>
    Response.json({ actionId, state: "unconfirmed", reasonCode: "user_abandoned" });
  mount();
  await click("native-action-verify");
  await waitFor(() => expect(screen.queryByTestId("native-action-anchor")).toBeNull());
  expect(posts).toEqual([]);
});
it.each(["outbox-verify-original", "native-verify", "native-abandon"])(
  "F1 发送锚和清单同 ID，经 %s 收敛后不复活服务端独有行",
  async (entry) => {
    sessionStorage.setItem(sendKey, "original");
    items = [{ ...queued, actionId: "original", owner: "native", state: "unconfirmed" }];
    rows = [{ actionId: "original", operation: "send", state: "unconfirmed" }];
    verify = (actionId) => Response.json({ actionId, state: "unconfirmed" });
    mount();
    await draft("新稿");
    await screen.findByTestId("native-receipt-unconfirmed");
    verify = (actionId) => Response.json({ actionId, state: "settled" });
    await click(entry);
    await waitFor(() => expect(screen.getByTestId("native-send")).toBeEnabled());
    expect(screen.queryByTestId("native-action-anchor")).toBeNull();
    expect(screen.queryByTestId("outbox-native-original")).toBeNull();
  }
);
it.each(["stop", "send", "control"])(
  "F1 %s 已收敛但删除存储失败，有可重试清理入口且不重发",
  async (kind) => {
    let key: string;
    let finishView: (() => void) | undefined;
    if (kind === "stop") {
      await restoreStop();
      key = "tuvis.opencodeNative.actionAnchors." + sessionId;
    } else if (kind === "send") {
      key = sendKey;
      sessionStorage.setItem(key, "send");
      verify = (actionId) => Response.json({ actionId, state: "unconfirmed" });
      mount();
      await draft("新消息");
      await screen.findByTestId("native-receipt-unconfirmed");
    } else {
      key = controlKey;
      sessionStorage.setItem(key, "control");
      items = [queued];
      // 本地控制锚在首个投影返回前就可见；明确控制这次无绑定 -> 有绑定的重挂。
      const firstView = new Promise<void>((resolve) => {
        finishView = resolve;
      });
      const original = globalThis.fetch;
      vi.stubGlobal(
        "fetch",
        vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
          if (new URL(String(input), "http://localhost").pathname.endsWith("/view"))
            await firstView;
          return original(input, init);
        })
      );
      mount();
      await screen.findByTestId("outbox-unknown");
      expect(screen.getByTestId("native-loading")).toBeVisible();
    }
    const old = Storage.prototype.removeItem;
    const spy = vi.spyOn(Storage.prototype, "removeItem").mockImplementation(function (
      this: Storage,
      k
    ) {
      if (k === key) throw Error("quota");
      old.call(this, k);
    });
    verify = (actionId) => Response.json({ actionId, state: "settled" });
    if (kind === "control") {
      const initialBox = screen.getByTestId("outbox-unknown");
      const checking = controlVerify();
      finishView!();
      await screen.findByTestId("outbox-retract-queued");
      await checking;
      expect(initialBox.isConnected).toBe(false);
      expect(
        vi
          .mocked(fetch)
          .mock.calls.filter(
            ([url, init]) =>
              String(url).endsWith("/actions/control/verify") && init?.method === "POST"
          )
      ).toHaveLength(1);
    } else await click(kind === "stop" ? "native-action-verify" : "native-verify");
    await waitFor(() => expect(spy).toHaveBeenCalledWith(key));
    expect(sessionStorage.getItem(key)).not.toBeNull();
    const retry = await screen.findByTestId("oc-anchor-cleanup");
    spy.mockRestore();
    if (kind === "send") expect(screen.getByTestId("native-send")).toBeDisabled();
    fireEvent.click(retry);
    await waitFor(() => expect(sessionStorage.getItem(key)).toBeNull());
    await waitFor(() =>
      expect(
        screen.getByTestId(kind === "control" ? "outbox-retract-queued" : "native-" + kind)
      ).toBeEnabled()
    );
    expect(posts).toHaveLength(kind === "stop" ? 1 : 0);
  }
);
it("F1 清锚时读取失败也能本地重试，期间新意图的 ID 不被旧清理删除", async () => {
  const id = await restoreStop();
  const key = "tuvis.opencodeNative.actionAnchors." + sessionId;
  const original = Storage.prototype.getItem;
  const spy = vi.spyOn(Storage.prototype, "getItem").mockImplementation(function (
    this: Storage,
    k
  ) {
    if (k === key) throw Error("read denied");
    return original.call(this, k);
  });
  verify = (actionId) => Response.json({ actionId, state: "settled" });
  await click("native-action-verify");
  const retry = await screen.findByTestId("oc-anchor-cleanup");
  spy.mockRestore();
  const old = JSON.parse(sessionStorage.getItem(key)!);
  expect(old[0].actionId).toBe(id);
  const other = { ...old[0], actionId: "new", windowIdentity: "b" };
  sessionStorage.setItem(key, JSON.stringify([...old, other]));
  fireEvent.click(retry);
  await waitFor(() => expect(JSON.parse(sessionStorage.getItem(key)!)).toEqual([other]));
  expect(posts).toHaveLength(1);
});

it.each([false, true])(
  "F2 同窗多条恢复锚：核对中读失败只清本条，清理重建其余本机行且不重发，读回后再次中断 %s",
  async (failAgain) => {
    const key = "tuvis.opencodeNative.actionAnchors." + sessionId;
    const stop = {
      actionId: "stop-a",
      kind: "stop",
      targetId: sessionId,
      windowIdentity: "a",
      at: Date.now(),
    };
    const decision = { ...stop, actionId: "decision-a", kind: "decide", targetId: "permission" };
    const foreign = { ...stop, actionId: "stop-b", windowIdentity: "b" };
    sessionStorage.setItem(key, JSON.stringify([decision, stop, foreign]));
    view.runtimeState = "running";
    render(<Panel sessionId={sessionId} windowIdentity="a" allowLegacy={false} />);
    const stopButton = await screen.findByTestId("native-stop");
    expect(stopButton).toBeDisabled();
    const currentIds = () =>
      screen.queryAllByTestId("native-action-anchor").map((row) => row.dataset.actionId);
    expect(currentIds()).toEqual([decision.actionId, stop.actionId]);
    const read = Storage.prototype.getItem;
    const denied = vi.spyOn(Storage.prototype, "getItem").mockImplementation(function (
      this: Storage,
      k
    ) {
      if (k === key) throw Error("temporary denial");
      return read.call(this, k);
    });
    verify = (actionId) => Response.json({ actionId, state: "settled" });
    fireEvent.click(screen.getAllByTestId("native-action-verify")[0]);
    const retry = await screen.findByTestId("oc-anchor-cleanup");
    expect.soft(currentIds()).toEqual([stop.actionId]);
    expect.soft(stopButton).toBeDisabled();
    denied.mockRestore();
    const added = { ...stop, actionId: "other-a", kind: "retract", targetId: "inbox" };
    sessionStorage.setItem(key, JSON.stringify([decision, stop, foreign, added]));
    let reads = 0;
    const afterWrite = vi.spyOn(Storage.prototype, "getItem").mockImplementation(function (
      this: Storage,
      k
    ) {
      if (k === key && failAgain && ++reads > 2) throw Error("new denial after successful check");
      return read.call(this, k);
    });
    const count = vi.mocked(fetch).mock.calls.length;
    fireEvent.click(retry);
    await waitFor(() => expect(screen.queryByTestId("oc-anchor-cleanup")).toBeNull());
    expect(vi.mocked(fetch).mock.calls).toHaveLength(count);
    expect.soft(currentIds()).toEqual([stop.actionId, added.actionId]);
    afterWrite.mockRestore();
    expect(stopButton).toBeDisabled();
    expect(JSON.parse(sessionStorage.getItem(key)!)).toEqual([stop, foreign, added]);
    const row = screen
      .getAllByTestId("native-action-anchor")
      .find((el) => el.dataset.actionId === stop.actionId);
    expect(row).toBeDefined();
    fireEvent.click(within(row!).getByTestId("native-action-verify"));
    await waitFor(() => expect(stopButton).toBeEnabled());
    expect(JSON.parse(sessionStorage.getItem(key)!)).toEqual([foreign, added]);
    expect(posts).toEqual([]);
  }
);

it.each(["confirmed", "not_accepted", "refused", "unconfirmed", "wrong"])(
  "F2 旧实例立即发送迟回 %s 后，同窗控制和清单一致，原消息与其他窗、新动作分别保留",
  async (outcome) => {
    let finish!: (response: Response) => void;
    const request = new Promise<Response>((resolve) => {
      finish = resolve;
    });
    const original = globalThis.fetch;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = new URL(String(input), "http://localhost");
        if (url.pathname.endsWith("/actions") && init?.method === "POST") {
          const body = JSON.parse(String(init.body));
          posts.push(body);
          if (posts.length === 1) return request;
          return Response.json({ actionId: body.actionId, state: "unconfirmed" });
        }
        return original(input, init);
      })
    );
    const panel = () =>
      render(<Panel sessionId={sessionId} windowIdentity="a" allowLegacy={false} />);
    view.runtimeState = "idle";
    items = [{ ...queued, text: "旧消息" }];
    const first = panel();
    await click("outbox-prioritize-queued");
    await waitFor(() => expect(posts).toHaveLength(1));
    const id = posts[0].actionId;
    expect(sessionStorage.getItem(controlKey)).toBe(id);
    first.unmount();
    const foreignKey = controlKey.slice(0, -1) + "b";
    sessionStorage.setItem(foreignKey, "other-window");
    items = [
      { ...queued, owner: "native", state: "unconfirmed" },
      { ...queued, actionId: "next", text: "新消息" },
    ];
    rows = [
      { actionId: id, operation: "prioritize_outbox", state: "dispatching" },
      { actionId: queued.actionId, operation: "send", state: "unconfirmed" },
    ];
    panel();
    const next = await screen.findByTestId("outbox-prioritize-next");
    await screen.findByTestId("outbox-unknown");
    await screen.findAllByTestId("native-action-anchor");
    const currentIds = () =>
      screen.queryAllByTestId("native-action-anchor").map((row) => row.dataset.actionId);
    expect(currentIds()).toEqual([queued.actionId]);
    expect(next).toBeDisabled();
    await act(async () => {
      finish(
        outcome === "refused"
          ? Response.json({ error: "OC_GATE_BUSY" }, { status: 409 })
          : Response.json({
              actionId: outcome === "wrong" ? "mismatch" : id,
              state: outcome === "wrong" ? "confirmed" : outcome,
            })
      );
      await request;
    });
    if (outcome === "unconfirmed" || outcome === "wrong") {
      expect(sessionStorage.getItem(controlKey)).toBe(id);
      expect(next).toBeDisabled();
      verify = (actionId) => Response.json({ actionId, state: "settled" });
      await controlVerify();
    }
    await waitFor(() => expect(next).toBeEnabled());
    expect(sessionStorage.getItem(controlKey)).toBeNull();
    expect(currentIds()).toEqual([queued.actionId]);
    expect(screen.getByTestId("outbox-native-queued")).toBeVisible();
    expect(sessionStorage.getItem(foreignKey)).toBe("other-window");
    fireEvent.click(next);
    await waitFor(() => expect(posts).toHaveLength(2));
    expect(sessionStorage.getItem(controlKey)).toBe(posts[1].actionId);
    expect(posts[1].actionId).not.toEqual(id);
    expect(currentIds()).toEqual([queued.actionId]);
  }
);

it("F2 旧 stop 终态迟回后重挂面板的同 ID 首次清单也同步退场", async () => {
  view.runtimeState = "running";
  const original = globalThis.fetch;
  let finish!: (response: Response) => void;
  const wait = new Promise<Response>((resolve) => {
    finish = resolve;
  });
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      if (
        init?.method === "POST" &&
        new URL(String(input), "http://localhost").pathname.endsWith("/actions")
      ) {
        posts.push(JSON.parse(String(init.body)));
        return wait;
      }
      return original(input, init);
    })
  );
  const first = mount();
  await click("native-stop");
  await waitFor(() => expect(posts).toHaveLength(1));
  const id = posts[0].actionId;
  first.unmount();
  rows = [{ actionId: id, state: "dispatching", operation: "stop_session" }];
  mount();
  await screen.findByTestId("native-action-anchor");
  expect(await screen.findByTestId("native-stop")).toBeDisabled();
  await act(async () => {
    finish(Response.json({ actionId: id, state: "settled" }));
    await wait;
  });
  await waitFor(() => expect(screen.getByTestId("native-stop")).toBeEnabled());
  expect(screen.queryByTestId("native-action-anchor")).toBeNull();
  expect(posts).toHaveLength(1);
});

it("F2 只从存储恢复的单槽发送锚再挂载遇到读失败，仍锁住原窗并提供核对", async () => {
  sessionStorage.setItem(sendKey, "old-send");
  verify = () => new Response(null, { status: 503 });
  const first = mount();
  await screen.findByTestId("native-recovery-verify");
  await waitFor(() =>
    expect(vi.mocked(fetch).mock.calls.some(([u]) => String(u).endsWith("/old-send/verify"))).toBe(
      true
    )
  );
  first.unmount();
  verify = (actionId) => Response.json({ actionId, state: "unconfirmed" });
  const original = Storage.prototype.getItem;
  const denied = vi.spyOn(Storage.prototype, "getItem").mockImplementation(function (
    this: Storage,
    key
  ) {
    if (key === sendKey) throw Error("denied");
    return original.call(this, key);
  });
  mount();
  await draft("新稿");
  expect(screen.getByTestId("native-send")).toBeDisabled();
  await screen.findByTestId("native-verify");
  denied.mockRestore();
  verify = (actionId) => Response.json({ actionId, state: "settled" });
  await click("native-verify");
  await waitFor(() => expect(screen.getByTestId("native-send")).toBeEnabled());
  expect(sessionStorage.getItem(sendKey)).toBeNull();
  expect(posts).toEqual([]);
});

it.each([false, true])(
  "联合 F1 已受理跨刷新仍可核对和放弃，收件箱不可读=%s",
  async (unavailable) => {
    view.runtimeState = "idle";
    view.operationDecisions = { send: base.operationDecisions.send };
    mount();
    await draft("原消息");
    await click("native-send");
    await screen.findByTestId("native-verify");
    const actionId = posts[0].actionId;
    const nativeId = "msg_" + actionId;
    const accepted = { actionId, nativeId, operation: "send", state: "acknowledged" };
    rows = [accepted];
    items = [{ ...accepted, owner: "native", textSummary: "原消息", attachmentCount: 0 }];
    view.inbox = unavailable ? [] : [{ id: nativeId, text: "原消息", delivery: "queue" }];
    view.inboxUnavailable = unavailable ? "OC_READ_BUSY" : null;
    view.previousDispatchReason = "previous_dispatch_unverified";
    verify = (id) => {
      expect(id).toBe(actionId);
      return Response.json(accepted);
    };
    await click("native-verify");
    await waitFor(() => expect(sessionStorage.getItem(sendKey)).toBeNull());
    expect(readActionAnchors(sessionId).map((row) => row.actionId)).toContain(actionId);
    reset();
    mount();
    await draft("下一条新意图");
    expect(screen.getByTestId("native-send")).toBeDisabled();
    const row = await screen.findByTestId("native-action-anchor");
    expect(row.dataset.actionId).toBe(actionId);
    fireEvent.click(within(row).getByTestId("native-action-verify"));
    await screen.findByTestId("native-action-verify-note");
    expect(posts).toHaveLength(1);
    abandon = (id) => {
      expect(id).toBe(actionId);
      view.previousDispatchReason = "previous_dispatch_waiting";
      view.previousDispatchRevision = "secret-new";
      rows = [];
      return Response.json({ ...accepted, reasonCode: "user_abandoned" });
    };
    await click("native-action-abandon");
    await waitFor(() => expect(screen.getByTestId("native-send")).toBeEnabled());
    expect(readActionAnchors(sessionId)).toEqual([]);
    expect(posts).toHaveLength(1);
    vi.mocked(window.confirm).mockReturnValueOnce(false);
    await click("native-send");
    expect(posts).toHaveLength(1);
    await click("native-send");
    expect(posts).toHaveLength(2);
    expect(posts[1].actionId).not.toBe(actionId);
  }
);

it("联合 F1 空闲时仅本人待发且无原因，也可按需核对失效设备", async () => {
  view.runtimeState = "idle:succeeded";
  items = [queued];
  reviews = [{ status: "unsent", revision: "secret-archive" }];
  mount();
  await screen.findByTestId("outbox-preview-queued");
  expect(archive).toHaveLength(0);
  await click("oc-archive-review");
  await screen.findByTestId("oc-archive-confirm");
  expect(archive).toHaveLength(1);
  expect(posts).toEqual([]);
});

it.each(["", "   ", "  完整正文\n第二行  "])(
  "旧无窗撤回仅恢复非空的完整正文 %j",
  async (draftText) => {
    const original = globalThis.fetch;
    let withdrawn = false;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        if (String(input).endsWith("/withdraw-legacy")) {
          withdrawn = true;
          return Response.json({
            actionId: "queued",
            state: "not_sent",
            reasonCode: "outbox_retracted",
            draftText,
          });
        }
        if (String(input).includes("/outbox"))
          return Response.json({
            sessionId,
            revision: 1,
            paused: false,
            items: [],
            legacyItems: withdrawn
              ? []
              : [
                  {
                    ...queued,
                    attachmentCount: 2,
                    isOwner: true,
                    ownerRevoked: false,
                    canWithdrawToDraft: true,
                  },
                ],
          });
        return original(input, init);
      })
    );
    mount();
    await draft("输入框原稿");
    await click("outbox-legacy-withdraw-queued");
    await waitFor(() => expect(screen.queryByTestId("outbox-legacy-withdraw-queued")).toBeNull());
    expect(window.confirm).toHaveBeenCalledWith(expect.stringContaining("2"));
    expect(screen.getByTestId("native-input")).toHaveValue(
      draftText.trim() ? draftText : "输入框原稿"
    );
  }
);
