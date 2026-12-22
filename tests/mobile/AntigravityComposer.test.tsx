import {
  actionSizeError,
  appReplyEnabled,
  cliIntent,
  ownsReceipt,
  type ControlView,
  type Receipt,
  type Ticket,
} from "@/mobile/antigravity/api";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, afterAll, beforeAll, it, expect, vi } from "vitest";
import SessionDetail from "@/mobile/SessionDetail";
import type { Session } from "@/types/session";
import { advancePairingEpoch } from "@/mobile/pairing-epoch";
import { pinZhNavigator } from "./pinZhNavigator";

let unpin: () => void;
beforeAll(async () => {
  unpin = await pinZhNavigator();
});
afterAll(() => unpin());
afterEach(() => {
  cleanup();
  advancePairingEpoch();
  vi.unstubAllGlobals();
});
const view = {
  viewId: "stable",
  hostId: "h",
  sessionId: "s",
  form: "cli",
  binding: "b",
  phase: "idle",
  allowed: ["send"],
};
function detail(id = "s") {
  return (
    <SessionDetail
      session={
        {
          id,
          agentType: "antigravity",
          form: "cli",
          status: "idle",
          pid: 1,
          projectPath: "/tmp",
        } as Session
      }
      expectedHostId="h"
      onBack={() => {}}
    />
  );
}
function install(post: (id: string) => Promise<Response>, override = {}) {
  const mock = vi.fn(async (path: string, init?: RequestInit) => {
    const url = new URL(path, "https://example.org");
    if (path.includes("/session-messages"))
      return Response.json({
        hostId: "h",
        antigravity: {
          sessionId: "s",
          form: "cli",
          reason: "recorded",
          pending: false,
          capabilities: { read: true },
          control: {
            hostId: "h",
            sessionId: "s",
            form: "cli",
            phase: "unknown",
            allowed: [],
            reason: "antigravity_read_only",
          },
        },
        messages: [{ seq: 1, role: "user", kind: "user", content: "original" }],
      });
    if (path.includes("/antigravity/view?")) return Response.json({ ...view, ...override });
    if (path.endsWith("/antigravity/actions")) return post(JSON.parse(String(init?.body)).actionId);
    if (path.includes("/antigravity/receipt?"))
      return receipt(url.searchParams.get("action_id")!, "applied");
    throw Error("unexpected");
  });
  vi.stubGlobal("fetch", mock);
  return mock;
}
function receipt(actionId: string, state: string) {
  return Response.json({ hostId: "h", sessionId: "s", actionId, state });
}
async function submit() {
  const box = await screen.findByRole("textbox");
  fireEvent.change(box, { target: { value: "draft" } });
  fireEvent.change(box, { target: { value: "" } });
  fireEvent.change(box, { target: { value: "first" } });
  const button = screen.getByRole("button", { name: "发送" });
  fireEvent.click(button);
  fireEvent.click(button);
  return box;
}
it("agy_p4_t15 freezes one send, preserves newer edits and only reads back accepted", async () => {
  let finish!: () => void;
  const mock = install(
    (id) =>
      new Promise((resolve) => {
        finish = () => resolve(receipt(id, "accepted"));
      })
  );
  render(detail());
  const box = await submit();
  fireEvent.change(box, { target: { value: "second" } });
  const posts = () => mock.mock.calls.filter(([, init]) => init?.method === "POST");
  expect(posts()).toHaveLength(1);
  const req = JSON.parse(String(posts()[0][1]?.body));
  expect(req).toEqual({
    expectedHostId: "h",
    sessionId: "s",
    binding: "b",
    actionId: expect.any(String),
    kind: "send",
    text: "first",
    objectIds: [],
  });
  await act(async () => finish());
  expect(await screen.findByText(/已受理/)).toBeVisible();
  fireEvent.click(screen.getByText("核对送达"));
  expect(await screen.findByText("原会话已确认送达")).toBeVisible();
  expect(box).toHaveValue("second");
  expect(posts()).toHaveLength(1);
  expect(screen.getAllByText("original")).toHaveLength(1);
});
it("agy_p4_t15 only gets unknown after switching back", async () => {
  const post = vi.fn(async () => {
    throw Error("lost");
  });
  install(post);
  const page = render(detail());
  await submit();
  await screen.findByText(/结果未知/);
  page.rerender(detail("other"));
  expect(screen.queryByRole("textbox")).toBeNull();
  page.rerender(detail());
  await screen.findByText("原会话已确认送达");
  expect(post).toHaveBeenCalledTimes(1);
});
it.each([
  { phase: "busy" },
  { binding: "" },
  { pending: {} },
  { hostId: "other" },
  { form: "app" },
  { phase: "blocked" },
  { allowed: [] },
])("agy_p4_t15 fails closed %j", async (override) => {
  const mock = install(vi.fn(), override);
  render(detail());
  await waitFor(() => expect(mock).toHaveBeenCalledTimes(2));
  expect(screen.queryByRole("textbox")).toBeNull();
});

it("agy_p4_t15 applies a receipt only to the matching confirmation", () => {
  const req: Ticket = { expectedHostId: "h", sessionId: "s", binding: "v", actionId: "a" };
  const ok: Receipt = { hostId: "h", sessionId: "s", actionId: "a", state: "applied" };
  expect(ownsReceipt(req, ok, 2, 2)).toBe(true);
  expect(ownsReceipt(req, { ...ok, actionId: "old" }, 2, 2)).toBe(false);
  expect(ownsReceipt(req, ok, 2, 3)).toBe(false);
});
it("agy_p4_t15 does not turn a legacy or busy view into a direct send", () => {
  const v: ControlView = {
    viewId: "stable",
    hostId: "h",
    sessionId: "s",
    binding: "b",
    form: "cli",
    phase: "busy",
    allowed: ["send"],
  };
  expect(cliIntent(undefined)).toBeNull();
  expect(cliIntent(v)).toBeNull();
  expect(cliIntent({ ...v, allowed: ["send", "queue"] })).toBe("queue");
});
it.each(["switch", "pair"] as const)("agy_p4_t15 ignores late delivery after %s", async (mode) => {
  let finish!: () => void;
  const mock = install(
    (id) =>
      new Promise((resolve) => {
        finish = () => resolve(receipt(id, "applied"));
      })
  );
  const page = render(detail());
  await submit();
  if (mode === "switch") page.rerender(detail("other"));
  else
    act(() => {
      advancePairingEpoch();
    });
  await act(async () => finish());
  expect(screen.queryByText("原会话已确认送达")).toBeNull();
  expect(mock.mock.calls.filter(([path]) => path.includes("/receipt?"))).toHaveLength(0);
});
it("agy_p4_t15 preserves a draft across offline and blocks stale send", async () => {
  const post = vi.fn();
  install(post);
  render(detail());
  const box = await screen.findByRole("textbox");
  fireEvent.change(box, { target: { value: "draft" } });
  fireEvent.offline(window);
  expect(screen.queryByRole("button", { name: "发送" })).toBeNull();
  fireEvent.online(window);
  expect(await screen.findByRole("textbox")).toHaveValue("draft");
  expect(post).not.toHaveBeenCalled();
});
it("agy_p4_t15 removes controls on a revoked pairing", async () => {
  install(async () => new Response(null, { status: 403 }));
  render(detail());
  await submit();
  await waitFor(() => expect(screen.queryByText("original")).toBeNull());
  expect(screen.queryByRole("button", { name: "发送" })).toBeNull();
});
it("agy_p4_t15 only explicit notSent allows another attempt with unchanged text", async () => {
  const post = vi.fn(async (id: string) => receipt(id, "notSent"));
  install(post);
  render(detail());
  await submit();
  await screen.findByText("已确认未发送");
  expect(screen.getByRole("textbox")).toHaveValue("first");
  expect(post).toHaveBeenCalledTimes(1);
});
it("agy_p4_t15 keeps editor focus during control refresh and hides stale submit", async () => {
  const mock = install(vi.fn());
  render(detail());
  const box = await screen.findByRole("textbox");
  act(() => box.focus());
  fireEvent.change(box, { target: { value: "new draft" } });
  mock
    .mockResolvedValueOnce(
      Response.json({
        hostId: "h",
        antigravity: {
          sessionId: "s",
          form: "cli",
          reason: "recorded",
          pending: false,
          capabilities: { read: true },
          control: {
            hostId: "h",
            sessionId: "s",
            form: "cli",
            phase: "unknown",
            allowed: [],
            reason: "antigravity_read_only",
          },
        },
        messages: [],
      })
    )
    .mockImplementationOnce(() => new Promise(() => {}));
  fireEvent.focus(window);
  await waitFor(() => expect(mock).toHaveBeenCalledTimes(4));
  expect(screen.queryByRole("button", { name: "发送" })).toBeNull();
  expect(box).toHaveFocus();
});
it.each(["unsent", "edited", "same", "unchanged"])(
  "agy_p4_t15 isolates %s drafts across cards and clears on pairing change",
  async (mode) => {
    const post = vi.fn(async (id: string) => receipt(id, "unknown"));
    install(post);
    const page = render(detail());
    const box = mode === "unsent" ? await screen.findByRole("textbox") : await submit();
    if (mode !== "unchanged") fireEvent.change(box, { target: { value: "second" } });
    if (mode === "same") fireEvent.change(box, { target: { value: "first" } });
    if (mode !== "unsent") await screen.findByText(/结果未知/);
    page.rerender(detail("other"));
    page.rerender(detail());
    if (mode !== "unsent") await screen.findByText("原会话已确认送达");
    expect(await screen.findByRole("textbox")).toHaveValue(
      mode === "unchanged" ? "" : mode === "same" ? "first" : "second"
    );
    expect(post).toHaveBeenCalledTimes(mode === "unsent" ? 0 : 1);
    act(() => {
      advancePairingEpoch();
    });
    expect(await screen.findByRole("textbox")).toHaveValue("");
  }
);

it("agy_p4_t15 requires separate confirmation after a fast notSent", async () => {
  const post = vi.fn(async (id: string) => receipt(id, "notSent"));
  install(post);
  render(detail());
  const box = await screen.findByRole("textbox");
  fireEvent.change(box, { target: { value: "first" } });
  const first = screen.getByRole("button", { name: "发送" });
  fireEvent.click(first, { detail: 1 });
  await screen.findByText("已确认未发送");
  fireEvent.click(first, { detail: 2 });
  expect(post).toHaveBeenCalledTimes(1);
  const retry = screen.getByRole("button", { name: "准备重试" });
  fireEvent.click(retry);
  expect(post).toHaveBeenCalledTimes(1);
  const confirm = screen.getByRole("button", { name: "确认重新发送" });
  expect(fireEvent.keyDown(confirm, { key: "Enter", repeat: true })).toBe(false);
  fireEvent.click(confirm);
  await screen.findByText("已确认未发送");
  expect(post).toHaveBeenCalledTimes(2);
});
it.each([false, true])(
  "agy_p4_t15 rejects old view during post-delivery refresh, previous read pending %s",
  async (inFlight) => {
    let finish!: () => void;
    const mock = install(
      (id) =>
        new Promise((resolve) => {
          finish = () => resolve(receipt(id, "applied"));
        })
    );
    render(detail());
    const box = await submit();
    fireEvent.change(box, { target: { value: "next" } });
    act(() => box.focus());
    const reads = () => mock.mock.calls.filter(([path]) => path.includes("session-messages"));
    if (inFlight) {
      mock.mockImplementationOnce(() => new Promise(() => {}));
      fireEvent.focus(window);
    }
    mock.mockImplementationOnce(() => new Promise(() => {}));
    await act(async () => finish());
    expect(screen.queryByRole("button", { name: "发送" })).toBeNull();
    expect(reads()).toHaveLength(inFlight ? 3 : 2);
    if (inFlight) expect(reads()[1][1]?.signal?.aborted).toBe(true);
    expect(box).toHaveFocus();
    expect(box).toHaveValue("next");
  }
);

it.each([
  ["界".repeat(11000), 32],
  ['"'.repeat(32768), 64],
  ["\u0001".repeat(12000), 64],
  ["\\".repeat(32768), 64],
] as const)("agy_p4_t15 validates escaped request %# before marking", async (text, limit) => {
  const post = vi.fn(async (id: string) => receipt(id, "applied"));
  install(post);
  render(detail());
  const box = await screen.findByRole("textbox");
  fireEvent.change(box, { target: { value: text } });
  fireEvent.click(screen.getByRole("button", { name: "发送" }));
  expect(post).not.toHaveBeenCalled();
  expect(Object.keys(sessionStorage).filter((k) => k.startsWith("tuvis.agy.check."))).toHaveLength(
    0
  );
  expect(box).toHaveValue(text);
  expect(screen.getByRole("alert")).toHaveTextContent(limit + " KiB");
  fireEvent.change(box, { target: { value: "fixed" } });
  expect(screen.queryByRole("alert")).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "发送" }));
  await screen.findByText("原会话已确认送达");
  expect(post).toHaveBeenCalledTimes(1);
});

it.each(["other device busy", "expired binding", "lost response"])(
  "agy_p4_t15 checks the original rejection after %s",
  async (mode) => {
    const post = vi.fn(async (id: string) => {
      if (post.mock.calls.length > 1) return receipt(id, "applied");
      if (mode === "lost response") throw Error("lost");
      return new Response(null, { status: 409 });
    });
    const mock = install(post);
    render(detail());
    await submit();
    await screen.findByText(/结果未知/);
    await waitFor(() => expect(screen.getByRole("button", { name: "发送" })).toBeDisabled());
    const id = post.mock.calls[0][0];
    for (const status of [404, 429]) {
      mock.mockResolvedValueOnce(new Response(null, { status }));
      fireEvent.click(screen.getByText("核对送达"));
      await waitFor(() => expect(screen.getByText("核对送达")).toBeEnabled());
      expect(screen.queryByText("准备重试")).toBeNull();
    }
    mock.mockResolvedValueOnce(receipt(id, "notSent"));
    fireEvent.click(screen.getByText("核对送达"));
    fireEvent.click(await screen.findByText("准备重试"));
    expect(post).toHaveBeenCalledTimes(1);
    expect(
      mock.mock.calls
        .filter(([path]) => path.includes("/receipt?"))
        .map(([path]) => new URL(path, "https://example.org").searchParams.get("action_id"))
    ).toEqual([id, id, id]);
    fireEvent.click(screen.getByText("确认重新发送"));
    await screen.findByText("原会话已确认送达");
    expect(post).toHaveBeenCalledTimes(2);
    expect(post.mock.calls[1][0]).not.toBe(id);
  }
);

it.each([
  ["app", 503],
  ["cli", 503],
  ["app", 403],
  ["cli", 403],
  ["app", "host_changed"],
  ["app", "permission_denied"],
] as const)("agy_p4_t15 isolates another %s preview %s", async (form, failure) => {
  const post = vi.fn(async (id: string) => receipt(id, "unknown"));
  const mock = install(post);
  const page = render(detail());
  const box = await submit();
  await screen.findByText(/结果未知/);
  fireEvent.change(box, { target: { value: "next" } });
  mock
    .mockResolvedValueOnce(
      Response.json({
        hostId: "h",
        antigravity: {
          form,
          sessionId: "b",
          reason: "recorded",
          pending: false,
          capabilities: { read: true },
        },
        messages: [{ seq: 1, role: "user", kind: "user", content: "other" }],
        files: [{ path: "/tmp/result.md" }],
      })
    )
    .mockResolvedValueOnce(
      typeof failure === "string"
        ? Response.json({ error: failure }, { status: 403 })
        : new Response(null, { status: failure })
    );
  page.rerender(
    <SessionDetail
      session={
        {
          id: "b",
          form,
          agentType: "antigravity",
          status: "idle",
          pid: 2,
          projectPath: "/tmp",
        } as Session
      }
      expectedHostId="h"
      onBack={() => {}}
    />
  );
  fireEvent.click(await screen.findByText(/文件面板/));
  fireEvent.click(screen.getByText("/tmp/result.md"));
  if (failure === 403 || failure === "host_changed") await screen.findByText(/身份已失效/);
  else await screen.findByTestId("preview-error");
  page.rerender(detail());
  if (failure !== 403) await screen.findByText("原会话已确认送达");
  expect(await screen.findByRole("textbox")).toHaveValue(failure === 403 ? "" : "next");
  expect(mock.mock.calls.filter(([path]) => path.includes("/receipt?"))).toHaveLength(
    failure === 403 ? 0 : 1
  );
  expect(post).toHaveBeenCalledTimes(1);
});

it("agy_p4_t15 counts the complete UTF-8 request including all identity fields at the exact limit", () => {
  const req = {
    expectedHostId: "host",
    sessionId: "原会话",
    binding: "b",
    actionId: "a",
    kind: "send" as const,
    text: "",
    objectIds: [],
  };
  const overhead = new TextEncoder().encode(JSON.stringify(req)).length;
  const available = 65536 - overhead;
  const text = '"'.repeat(Math.floor(available / 2)) + "x".repeat(available % 2);
  expect(actionSizeError({ ...req, text })).toBeUndefined();
  expect(actionSizeError({ ...req, text, binding: "bb" })).toBe("requestTooLarge");
  expect(actionSizeError({ ...req, text: "a".repeat(32768) })).toBeUndefined();
  expect(actionSizeError({ ...req, text: "a".repeat(32769) })).toBe("textTooLarge");
});

it("agy_p4_t20_f1 keeps send-only readback when all writes disappear", async () => {
  const grant = { allowed: ["send"] };
  const mock = install(async () => {
    grant.allowed = [];
    throw Error("lost");
  }, grant);
  render(detail());
  await submit();
  await waitFor(() =>
    expect(mock.mock.calls.filter(([p]) => p.includes("/view?")).length).toBeGreaterThan(1)
  );
  fireEvent.click(await screen.findByRole("button", { name: "核对送达" }));
  await screen.findByText("原会话已确认送达");
  expect(mock.mock.calls.filter(([p]) => p.endsWith("/actions"))).toHaveLength(1);
  expect(mock.mock.calls.filter(([p]) => p.includes("/receipt?"))).toHaveLength(1);
});

function appDetail(id = "app-s", status: Session["status"] = "idle") {
  return (
    <SessionDetail
      session={
        {
          id,
          agentType: "antigravity",
          form: "app",
          status,
          pid: 1,
          projectPath: "/tmp",
        } as Session
      }
      expectedHostId="h"
      onBack={() => {}}
    />
  );
}

function installApp(post: (id: string) => Promise<Response>, override: Partial<ControlView> = {}) {
  const appView: ControlView = {
    viewId: "app-stable-1",
    hostId: "h",
    sessionId: "app-s",
    form: "app",
    binding: "ab",
    phase: "idle",
    allowed: ["send"],
    ...override,
  };
  const mock = vi.fn(async (path: string, init?: RequestInit) => {
    const url = new URL(path, "https://example.org");
    if (path.includes("/session-messages"))
      return Response.json({
        hostId: "h",
        antigravity: {
          sessionId: "app-s",
          form: "app",
          reason: "recorded",
          pending: false,
          capabilities: { read: true },
          officialUrl: "https://antigravity.google.com/r/A_b-12",
          control: {
            hostId: "h",
            sessionId: "app-s",
            form: "app",
            phase: "unknown",
            allowed: [],
            reason: "antigravity_read_only",
          },
        },
        messages: [{ seq: 1, role: "user", kind: "user", content: "app-original" }],
      });
    if (path.includes("/antigravity/view?")) return Response.json({ ...appView, ...override });
    if (path.endsWith("/antigravity/actions")) return post(JSON.parse(String(init?.body)).actionId);
    if (path.includes("/antigravity/receipt?"))
      return Response.json({
        hostId: "h",
        sessionId: "app-s",
        actionId: url.searchParams.get("action_id")!,
        state: "applied",
      });
    throw Error("unexpected: " + path);
  });
  vi.stubGlobal("fetch", mock);
  return mock;
}

it("agy_p4_t22 keeps app replies idle-only", () => {
  const v: ControlView = {
    hostId: "h",
    sessionId: "s",
    binding: "b",
    form: "app",
    phase: "idle",
    allowed: ["send"],
    modes: [],
  };
  expect(appReplyEnabled(v)).toBe(true);
  expect(appReplyEnabled({ ...v, phase: "busy" })).toBe(false);
  expect(appReplyEnabled({ ...v, allowed: [] })).toBe(false);
  expect(appReplyEnabled({ ...v, binding: undefined })).toBe(false);
  expect(appReplyEnabled({ ...v, form: "cli" })).toBe(false);
  expect(
    appReplyEnabled({
      ...v,
      pending: {
        id: "p1",
        revision: "1",
        turn: "t1",
        type: "permission",
        choices: [],
        summary: "s",
        questions: [],
      },
    })
  ).toBe(false);
});

it("agy_p4_t22 app readonly renders no composer controls", async () => {
  const mock = installApp(vi.fn(), { binding: undefined, phase: "unknown", allowed: [] });
  render(appDetail());
  await waitFor(() =>
    expect(mock.mock.calls.some(([p]) => p.includes("/antigravity/view?"))).toBe(true)
  );
  expect(screen.queryByRole("textbox")).toBeNull();
  expect(screen.queryByRole("button", { name: "发送" })).toBeNull();
  expect(document.querySelector('input[type="file"]')).toBeNull();
});

it("agy_p4_t22 app idle sends once without queue, upload, stop, or mode controls", async () => {
  const post = vi.fn(async (actionId: string) =>
    Response.json({ hostId: "h", sessionId: "app-s", actionId, state: "applied" })
  );
  const mock = installApp(post);
  render(appDetail());
  const box = await screen.findByRole("textbox");
  // 严禁出现附件上传、待发队列、暂停/恢复、停止、插队、模式控件
  expect(document.querySelector('input[type="file"]')).toBeNull();
  expect(screen.queryByText(/加入待发|待发队列|暂停|恢复|停止|插队|模式/)).toBeNull();
  fireEvent.change(box, { target: { value: "app short reply" } });
  const sendBtn = screen.getByRole("button", { name: "发送" });
  fireEvent.click(sendBtn);
  fireEvent.click(sendBtn);
  await screen.findByText("原会话已确认送达");
  const posts = mock.mock.calls.filter(([, init]) => init?.method === "POST");
  expect(posts).toHaveLength(1);
  const req = JSON.parse(String(posts[0][1]?.body));
  expect(req).toEqual({
    expectedHostId: "h",
    sessionId: "app-s",
    binding: "ab",
    actionId: expect.any(String),
    kind: "send",
    text: "app short reply",
    objectIds: [],
  });
  expect(req.queueOnly).toBeUndefined();
});

it("agy_p4_t22 app keeps editable draft and disables submit when turning busy", async () => {
  const post = vi.fn();
  const state: Partial<ControlView> = { phase: "idle", allowed: ["send"], binding: "ab" };
  installApp(post, state);
  const page = render(appDetail("app-s", "idle"));
  const box = await screen.findByRole("textbox");
  fireEvent.change(box, { target: { value: "keep my app draft" } });
  // 同代转 busy
  state.phase = "busy";
  state.allowed = [];
  state.binding = undefined;
  page.rerender(appDetail("app-s", "processing"));
  fireEvent(window, new Event("focus"));
  await waitFor(() => expect(screen.queryByRole("button", { name: "发送" })).toBeNull());
  expect(screen.getByRole("textbox")).toHaveValue("keep my app draft");
  expect(post).not.toHaveBeenCalled();
});

it("agy_p4_t22 app lost receipt checks only original actionId via GET and isolates markers from CLI", async () => {
  const post = vi.fn(async () => {
    throw Error("lost");
  });
  const mock = installApp(post);
  render(appDetail());
  const box = await screen.findByRole("textbox");
  fireEvent.change(box, { target: { value: "lost app msg" } });
  fireEvent.click(screen.getByRole("button", { name: "发送" }));
  await screen.findByText(/结果未知/);
  // marker 必须存入 app 域而非 cli 域
  const keys = Object.keys(sessionStorage).filter((k) => k.startsWith("tuvis.agy.check."));
  expect(keys.length).toBe(1);
  expect(keys[0]).toContain('"app"');
  expect(keys[0]).not.toContain('"cli"');
  fireEvent.click(screen.getByRole("button", { name: "核对送达" }));
  await screen.findByText("原会话已确认送达");
  expect(post).toHaveBeenCalledTimes(1);
  const gets = mock.mock.calls.filter(([p]) => p.includes("/antigravity/receipt?"));
  expect(gets).toHaveLength(1);
});

it("agy_p4_t22 app clears qualified view on generation change and avoids old draft resurrection", async () => {
  const post = vi.fn();
  const state: Partial<ControlView> = {
    viewId: "app-gen-1",
    phase: "idle",
    allowed: ["send"],
    binding: "ab1",
  };
  installApp(post, state);
  const page = render(appDetail("app-s", "idle"));
  const box = await screen.findByRole("textbox");
  fireEvent.change(box, { target: { value: "gen1 draft" } });
  // 语言服务换代，viewId 变更为 app-gen-2 且暂时 busy
  state.viewId = "app-gen-2";
  state.phase = "busy";
  state.allowed = [];
  state.binding = undefined;
  page.rerender(appDetail("app-s", "processing"));
  fireEvent(window, new Event("focus"));
  await waitFor(() => expect(screen.queryByRole("textbox")).toBeNull());
  expect(post).not.toHaveBeenCalled();
});

it("agy_p4_t22 app keeps focused empty draft mounted while busy until blur", async () => {
  const post = vi.fn();
  const state: Partial<ControlView> = {
    viewId: "app-focus-1",
    phase: "idle",
    allowed: ["send"],
    binding: "ab1",
  };
  installApp(post, state);
  const page = render(appDetail("app-s", "idle"));
  const box = await screen.findByRole("textbox");
  fireEvent.focus(box);
  fireEvent.change(box, { target: { value: "temp" } });
  state.phase = "busy";
  state.allowed = [];
  state.binding = undefined;
  page.rerender(appDetail("app-s", "processing"));
  fireEvent(window, new Event("focus"));
  await waitFor(() => expect(screen.queryByRole("button", { name: "发送" })).toBeNull());
  // 聚焦删空草稿期间保持挂载不失焦
  fireEvent.change(screen.getByRole("textbox"), { target: { value: "" } });
  expect(screen.getByRole("textbox")).toBeInTheDocument();
  // blur 后再卸载
  fireEvent.blur(screen.getByRole("textbox"));
  await waitFor(() => expect(screen.queryByRole("textbox")).toBeNull());
  expect(post).not.toHaveBeenCalled();
});

it.each(["plan", "mode"])(
  "agy_p4_t26 parent renewal preserves unresolved %s and only GETs its original action",
  async (kind) => {
    const control =
      kind === "plan"
        ? {
            binding: "old",
            turn: "t1",
            phase: "blocked",
            allowed: ["returnPlan"],
            pending: {
              id: "p",
              turn: "t1",
              revision: "v1",
              type: "plan",
              choices: ["returnPlan"],
              summary: "Review",
              questions: [],
              planFullContent: true,
              planText: "Full body",
            },
          }
        : {
            binding: "old",
            turn: "t1",
            currentMode: "normal",
            modes: ["normal", "plan"],
            modeRevision: "m1",
            allowed: ["mode"],
          };
    const mock = install(async () => new Promise<Response>(() => {}), control);
    render(detail());
    if (kind === "plan") {
      fireEvent.change(await screen.findByRole("textbox"), { target: { value: "keep draft" } });
      fireEvent.click(screen.getByText("退回意见"));
    } else {
      fireEvent.change(await screen.findByRole("combobox"), { target: { value: "plan" } });
      fireEvent.click(screen.getByText("切换模式"));
    }
    const posts = () => mock.mock.calls.filter(([path]) => path.endsWith("/actions"));
    await waitFor(() => expect(posts()).toHaveLength(1));
    const action = JSON.parse(String(posts()[0][1]?.body));
    control.binding = "new";
    fireEvent.focus(window);
    await waitFor(() => expect(posts()[0][1]?.signal?.aborted).toBe(true));
    if (kind === "plan") expect(await screen.findByRole("textbox")).toHaveValue("keep draft");
    fireEvent.click(await screen.findByText("核对结果"));
    await waitFor(() =>
      expect(
        mock.mock.calls.some(
          ([path, init]) =>
            path.includes("/receipt?") &&
            new URL(path, "https://example.org").searchParams.get("action_id") ===
              action.actionId &&
            (init?.method ?? "GET") === "GET"
        )
      ).toBe(true)
    );
    expect(posts()).toHaveLength(1);
  }
);

it.each(["cli", "app", "mode", "plan", "readonly", "incomplete"])(
  "agy_p4_t23 header reflects only actual %s decision eligibility",
  async (kind) => {
    const plan = kind === "plan" || kind === "incomplete";
    const control: Partial<ControlView> =
      kind === "mode"
        ? {
            turn: "t1",
            allowed: ["mode"],
            currentMode: "normal",
            modes: ["normal", "plan"],
            modeRevision: "m1",
          }
        : {
            turn: "t1",
            phase: "blocked",
            allowed: kind === "readonly" ? [] : plan ? ["acceptPlan"] : ["approve"],
            pending: {
              id: "request",
              turn: "t1",
              revision: "v1",
              type: plan ? "plan" : "permission",
              choices: [plan ? "acceptPlan" : "approve"],
              summary: "Pending summary",
              questions: [],
              planFullContent: kind === "plan",
              planText: "Plan body",
            },
          };
    const post = vi.fn();
    if (kind === "app") installApp(post, control);
    else install(post, control);
    render(kind === "app" ? appDetail() : detail());
    await screen.findByText(kind === "mode" ? "切换模式" : plan ? "计划审核" : "审批请求");
    if (kind === "readonly" || kind === "incomplete") {
      expect(screen.getByText(/无法发送消息或处理请求/)).toBeVisible();
    } else {
      expect(screen.queryByText(/无法发送消息或处理请求/)).toBeNull();
      expect(
        screen.getByText(kind === "mode" ? "切换模式" : plan ? "批准执行" : "允许一次")
      ).toBeVisible();
    }
    expect(screen.queryByRole("textbox")).toBeNull();
    expect(post).not.toHaveBeenCalled();
  }
);

it("agy_p4_t22 restores a busy App draft and checks only its original action after remount", async () => {
  const post = vi.fn(async (id: string) => {
    throw Error("lost " + id);
  });
  const state: Partial<ControlView> = {};
  const mock = installApp(post, state);
  const page = render(appDetail());
  fireEvent.change(await screen.findByRole("textbox"), { target: { value: "busy draft" } });
  fireEvent.click(screen.getByRole("button", { name: "发送" }));
  await screen.findByText(/结果未知/);
  page.unmount();
  Object.assign(state, { phase: "busy", allowed: [], binding: undefined });
  render(appDetail("app-s", "processing"));
  await screen.findByText("原会话已确认送达");
  const gets = mock.mock.calls.filter(([p]) => p.includes("/antigravity/receipt?"));
  expect(gets).toHaveLength(1);
  expect(gets[0][0]).toContain("action_id=" + post.mock.calls[0][0]);
  expect(screen.queryByRole("button", { name: "发送" })).toBeNull();
  expect(post).toHaveBeenCalledTimes(1);
});

it("agy_p4_t22 requires the current App viewId even after qualification", async () => {
  const post = vi.fn();
  const state: Partial<ControlView> = {};
  const mock = installApp(post, state);
  render(appDetail());
  fireEvent.change(await screen.findByRole("textbox"), { target: { value: "hold" } });
  state.viewId = undefined;
  fireEvent(window, new Event("focus"));
  await waitFor(() =>
    expect(
      mock.mock.calls.filter(([p]) => p.includes("/antigravity/view?")).length
    ).toBeGreaterThan(1)
  );
  await waitFor(() => expect(screen.queryByRole("button", { name: "发送" })).toBeNull());
  expect(screen.getByRole("textbox")).toHaveValue("hold");
  expect(post).not.toHaveBeenCalled();
});

it("agy_p4_t22 restores only the same busy App draft and waits for an explicit send", async () => {
  const post = vi.fn();
  const state: Partial<ControlView> = {};
  installApp(post, state);
  const page = render(appDetail());
  fireEvent.change(await screen.findByRole("textbox"), { target: { value: "local only" } });
  page.unmount();
  Object.assign(state, { phase: "busy", allowed: [], binding: undefined });
  render(appDetail());
  expect(await screen.findByRole("textbox")).toHaveValue("local only");
  expect(screen.queryByRole("button", { name: "发送" })).toBeNull();
  Object.assign(state, { phase: "idle", allowed: ["send"], binding: "new-ticket" });
  fireEvent(window, new Event("focus"));
  expect(await screen.findByRole("button", { name: "发送" })).toBeEnabled();
  expect(screen.getByRole("textbox")).toHaveValue("local only");
  expect(post).not.toHaveBeenCalled();
});

it.each(["mode", "plan"])(
  "agy_p4_t25 renewal keeps %s DOM, then checks consumed action after change",
  async (kind) => {
    const controls: Partial<ControlView> =
      kind === "mode"
        ? {
            turn: "t1",
            currentMode: "normal",
            modes: ["plan"],
            modeRevision: "m1",
            allowed: ["mode"],
          }
        : {
            turn: "t1",
            phase: "blocked",
            allowed: ["returnPlan"],
            pending: {
              type: "plan",
              id: "p",
              turn: "t1",
              revision: "v1",
              summary: "Review",
              choices: ["returnPlan"],
              questions: [],
              planFullContent: true,
              planText: "Full body",
            },
          };
    const mock = install(async (id) => receipt(id, "unknown"), controls);
    render(detail());
    const role = kind === "mode" ? "combobox" : "textbox";
    const field = await screen.findByRole(role);
    if (kind === "mode") expect(field).toHaveValue("normal");
    else expect(screen.getByText("待处理")).toBeVisible();
    field.focus();
    fireEvent.change(field, { target: { value: kind === "mode" ? "plan" : "keep" } });
    controls.binding = "changed";
    fireEvent.focus(window);
    await waitFor(() =>
      expect(mock.mock.calls.filter(([path]) => path.includes("/view?"))).toHaveLength(2)
    );
    expect(screen.getByRole(role)).toBe(field);
    expect(field).toHaveFocus();
    const actionName = kind === "mode" ? "切换模式" : "退回意见";
    // 请求已发起并不代表新票已到；续票期间旧表单留在屏上，但动作按钮禁用。
    await waitFor(() => expect(screen.getByRole("button", { name: actionName })).toBeEnabled());
    fireEvent.click(screen.getByRole("button", { name: actionName }));
    await screen.findByText("核对结果");
    Object.assign(controls, {
      pending: undefined,
      allowed: [],
      binding: undefined,
      modeRevision: "m2",
      currentMode: "plan",
    });
    fireEvent.focus(window);
    await waitFor(() => expect(screen.queryByRole(role)).toBeNull());
    fireEvent.click(await screen.findByText("核对结果"));
    await waitFor(() =>
      expect(mock.mock.calls.filter(([path]) => path.includes("/receipt?"))).toHaveLength(1)
    );
    expect(mock.mock.calls.filter(([path]) => path.endsWith("/actions"))).toHaveLength(1);
  }
);

it("agy_p4_t25 observed mode is only a label", async () => {
  const mock = install(vi.fn(), { binding: undefined, allowed: [] });
  const first = await mock("/session-messages");
  const data = await first.json();
  data.antigravity.control.currentMode = "auto";
  mock.mockResolvedValueOnce(Response.json(data));
  render(detail());
  expect(await screen.findByText(/上次观察到的模式.*auto/)).toBeVisible();
  expect(screen.queryByRole("combobox")).toBeNull();
});

it.each(["no_transcript", "no_completed_steps"])(
  "agy_p4_t25 statusline only %s cannot request controls",
  async (reason) => {
    const mock = install(vi.fn());
    const body = await (await mock("/session-messages")).json();
    mock.mockClear();
    Object.assign(body.antigravity, { reason, capabilities: { read: false } });
    body.antigravity.control.currentMode = "accept-edits";
    body.messages = [];
    mock.mockResolvedValueOnce(Response.json(body));
    render(detail());
    expect(await screen.findByText(/上次观察到的模式.*accept-edits/)).toBeVisible();
    expect(mock).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole("combobox")).toBeNull();
  }
);

it.each([null, { values: "invalid" }, { values: [null] }])(
  "agy_p4_t24 invalid question %# remains read-only",
  async (question) => {
    install(vi.fn(), {
      phase: "blocked",
      allowed: ["answer"],
      turn: "t",
      pending: {
        turn: "t",
        type: "questions",
        id: "q",
        revision: "1",
        questions: [question],
        summary: "Invalid",
        choices: [],
      },
    });
    render(detail());
    expect(await screen.findByText("待回答问题")).toBeVisible();
    expect(screen.queryByText("提交答案")).toBeNull();
    expect(screen.getByText("original")).toBeVisible();
  }
);

it.each(["order", "label", "values", "multiple", "permissions"])(
  "agy_p4_t24 f3 replaces same revision %s without repackaging a draft",
  async (change) => {
    const question = (id: string) => ({
      id,
      label: id,
      values: ["one", "two"],
      multiple: false,
      required: true,
      allowText: true,
    });
    const pending = {
      type: "questions",
      id: "same",
      revision: "r",
      turn: "t",
      summary: "Review",
      choices: [],
      questions: [question("A"), question("B")],
    };
    const control = {
      turn: "t",
      phase: "blocked",
      binding: "initial",
      allowed: ["answer"],
      pending,
    };
    const mock = install(vi.fn(), control);
    render(detail());
    const original = await screen.findByRole("textbox");
    fireEvent.change(original, { target: { value: "draft-A" } });
    fireEvent.click(screen.getByText("下一题"));
    fireEvent.change(screen.getByRole("textbox"), { target: { value: "draft-B" } });
    control.binding = "renewed";
    fireEvent.focus(window);
    await waitFor(() =>
      expect(mock.mock.calls.filter(([url]) => url.includes("/view?"))).toHaveLength(2)
    );
    expect(screen.getByRole("textbox")).toHaveValue("draft-B");
    if (change === "order") pending.questions.reverse();
    if (change === "label") pending.questions[0].label = "replacement";
    if (change === "values") pending.questions[0].values.reverse();
    if (change === "multiple") pending.questions[0].multiple = true;
    if (change === "permissions") pending.questions[0].allowText = false;
    control.binding = "next";
    fireEvent.focus(window);
    await waitFor(() =>
      expect(mock.mock.calls.filter(([url]) => url.includes("/view?"))).toHaveLength(3)
    );
    expect(await screen.findByText("1 / 2")).toBeVisible();
    expect(screen.queryByDisplayValue("draft-B")).toBeNull();
    expect(screen.getByText("提交答案")).toBeDisabled();
    expect(mock.mock.calls.filter(([url]) => url.endsWith("/actions"))).toHaveLength(0);
  }
);

it("agy_p4_t26 f3 replaces plan DOM and labels distinct old actions without retaining feedback", async () => {
  const pending = {
    type: "plan",
    id: "p",
    turn: "t",
    revision: "r",
    summary: "Review",
    questions: [],
    choices: ["returnPlan"],
    planFullContent: true,
    planText: "Body 0",
  };
  const control = { turn: "t", phase: "blocked", binding: "b0", allowed: ["returnPlan"], pending };
  const mock = install(async (id) => receipt(id, "unknown"), control);
  render(detail());
  for (let i = 0; i < 2; i++) {
    const field = await screen.findByRole("textbox");
    fireEvent.change(field, { target: { value: "local feedback " + i } });
    const body = screen.getByText("Body " + i);
    body.scrollTop = 85;
    fireEvent.click(screen.getByText("退回意见"));
    await waitFor(() => expect(screen.getAllByText("核对结果")).toHaveLength(i + 1));
    pending.planText = "Body " + (i + 1);
    control.binding = "b" + (i + 1);
    fireEvent.focus(window);
    const replacement = await screen.findByText(pending.planText);
    expect(replacement).not.toBe(body);
    expect(replacement.scrollTop).toBe(0);
    expect(screen.getByRole("textbox")).toHaveValue("");
    expect(screen.getByRole("textbox")).toBeEnabled();
  }
  const list = screen.getByRole("region", { name: "之前的操作" });
  expect(list.className).toContain("overflow-y-auto");
  const posts = mock.mock.calls.filter(([url]) => url.endsWith("/actions"));
  expect(posts).toHaveLength(2);
  for (const [, init] of posts)
    expect(list).toHaveTextContent(JSON.parse(String(init?.body)).actionId.slice(-8));
  expect(list).not.toHaveTextContent("local feedback");
  fireEvent.click(screen.getAllByText("核对结果")[0]);
  await waitFor(() =>
    expect(mock.mock.calls.filter(([url]) => url.includes("/receipt?"))).toHaveLength(1)
  );
  expect(screen.getByText("Body 2")).toBeVisible();
  expect(screen.getByRole("textbox")).toHaveValue("");
});

it("agy_p4_t27 confirms stop without queue permission", async () => {
  const mock = install(async (id) => receipt(id, "unknown"), {
    phase: "busy",
    turn: "r1",
    allowed: ["stop"],
  });
  render(detail());
  fireEvent.click(await screen.findByRole("button", { name: "停止" }));
  const confirm = screen.getByRole("button", { name: "确认停止" });
  fireEvent.click(confirm);
  fireEvent.click(confirm);
  await waitFor(() =>
    expect(mock.mock.calls.filter(([p]) => p.endsWith("/actions"))).toHaveLength(1)
  );
});

import TurnComposer from "@/mobile/antigravity/Composer";
it("agy_p4_t27 forgets A fallback after unticketed B then placeholder", () => {
  const draw = (v: Partial<ControlView>) => (
    <TurnComposer view={{ ...view, ...v } as ControlView} refresh={() => {}} />
  );
  const ui = render(draw({}));
  fireEvent.change(screen.getByRole("textbox"), { target: { value: "private A" } });
  ui.rerender(draw({ viewId: "B", binding: undefined, allowed: [] }));
  ui.rerender(draw({ viewId: undefined, binding: undefined, allowed: [] }));
  expect(screen.queryByDisplayValue("private A")).toBeNull();
  ui.rerender(draw({}));
  expect(screen.getByDisplayValue("private A")).toBeTruthy();
});
it("agy_p4_t27 lost stop only checks original id after refresh", async () => {
  const mock = install(
    async () => {
      throw Error("lost");
    },
    { phase: "busy", turn: "r1", allowed: ["stop"] }
  );
  render(detail());
  const first = await screen.findByRole("button", { name: "停止" });
  expect(fireEvent.keyDown(first, { key: "Enter", repeat: true })).toBe(false);
  fireEvent.click(first);
  const confirm = screen.getByRole("button", { name: "确认停止" });
  fireEvent.click(confirm, { detail: 2 });
  expect(mock.mock.calls.some(([p]) => p.endsWith("/actions"))).toBe(false);
  fireEvent.click(confirm);
  const check = await screen.findByRole("button", { name: "核对结果" });
  expect(screen.queryByRole("button", { name: "停止" })).toBeNull();
  fireEvent.click(check);
  await screen.findByText(/原会话已确认生效/);
  const posts = mock.mock.calls.filter(([p]) => p.endsWith("/actions"));
  expect(posts).toHaveLength(1);
  const body = JSON.parse(String(posts[0][1]?.body));
  expect(body).toEqual({
    kind: "stop",
    turn: "r1",
    binding: "b",
    sessionId: "s",
    expectedHostId: "h",
    actionId: expect.any(String),
  });
  expect(
    mock.mock.calls
      .filter(([p]) => p.includes("/receipt?"))
      .map(([p]) => new URL(p, "https://example.org").searchParams.get("action_id"))
  ).toEqual([body.actionId]);
});
it("agy_p4_t27 invalidates confirmation on blur, ticket rotation and turn change", async () => {
  const mock = install(async (id) => receipt(id, "applied"), {
    phase: "busy",
    turn: "r1",
    allowed: ["stop"],
  });
  const ui = render(detail());
  fireEvent.click(await screen.findByRole("button", { name: "停止" }));
  fireEvent.blur(window);
  expect(screen.queryByRole("button", { name: "确认停止" })).toBeNull();
  ui.unmount();
  const draw = (binding: string, turn: string) => (
    <TurnComposer
      view={{ ...view, form: "cli", binding, turn, allowed: ["stop"], phase: "busy" }}
      refresh={() => {}}
    />
  );
  const next = render(draw("a", "1"));
  for (const [token, turn] of [
    ["b", "1"],
    ["b", "2"],
    [" ", "2"],
  ]) {
    fireEvent.click(screen.getByRole("button", { name: "停止" }));
    next.rerender(draw(token, turn));
    expect(screen.queryByRole("button", { name: "确认停止" })).toBeNull();
  }
  expect(screen.queryByRole("button", { name: "停止" })).toBeNull();
  expect(mock.mock.calls.some(([p]) => p.endsWith("/actions"))).toBe(false);
});
it("agy_p4_t27 in-flight old result cannot stop a successor", async () => {
  let finish!: () => void;
  const mock = install(
    (id) =>
      new Promise((resolve) => {
        finish = () => resolve(receipt(id, "applied"));
      })
  );
  const draw = (turn: string) => (
    <TurnComposer
      view={{ ...view, form: "cli", turn, allowed: ["stop"], phase: "busy" }}
      refresh={() => {}}
    />
  );
  const ui = render(draw("1"));
  fireEvent.click(screen.getByRole("button", { name: "停止" }));
  fireEvent.click(screen.getByRole("button", { name: "确认停止" }));
  expect(screen.queryByRole("button", { name: "停止" })).toBeNull();
  ui.rerender(draw("2"));
  await act(async () => finish());
  expect(screen.getByRole("button", { name: "停止" })).toBeEnabled();
  expect(mock.mock.calls.filter(([p]) => p.endsWith("/actions"))).toHaveLength(1);
});
import { prefix as checkPrefix, remember as rememberCheck } from "@/mobile/antigravity/markers";
it.each(["send", "outbox", "deferred"])(
  "agy_p4_t27 pending %s suppresses stop with no queue permission",
  (kind) => {
    const k = checkPrefix + JSON.stringify(["h", "s", "cli", kind, "stable"]);
    rememberCheck(
      k,
      kind === "send" ? "a1" : JSON.stringify({ kind: "takeBack", actionId: "a1", revision: "2" })
    );
    render(
      <TurnComposer
        view={{ ...view, form: "cli", turn: "1", allowed: ["stop"], phase: "busy" }}
        refresh={() => {}}
      />
    );
    expect(screen.queryByRole("button", { name: "停止" })).toBeNull();
    rememberCheck(k);
  }
);

import { PreviousDecisions as TurnHistory } from "@/mobile/antigravity/PreviousDecisions";
import { currentPairingEpoch } from "@/mobile/pairing-epoch";
it.each(["direct", "checked"])(
  "agy_p4_t27 %s applied survives blank placeholder and rotated ticket",
  async (path) => {
    const mock = install(async (id) => receipt(id, path === "direct" ? "applied" : "unknown"));
    const draw = (binding?: string, turn = "r1", viewId = "stable") => {
      const v: ControlView = {
        ...view,
        form: "cli",
        binding,
        turn: binding ? turn : undefined,
        viewId: binding ? viewId : undefined,
        phase: binding ? "busy" : "unknown",
        allowed: binding ? ["stop"] : [],
      };
      return (
        <>
          <TurnHistory view={v} epoch={currentPairingEpoch()} expire={() => {}} />
          <TurnComposer view={v} refresh={() => {}} />
        </>
      );
    };
    const ui = render(draw("first"));
    fireEvent.click(screen.getByRole("button", { name: "停止" }));
    await act(async () => fireEvent.click(screen.getByRole("button", { name: "确认停止" })));
    if (path === "checked") {
      ui.rerender(draw("second"));
      fireEvent.click(screen.getByRole("button", { name: "核对结果" }));
      await screen.findByText(/原会话已确认生效/);
    }
    ui.rerender(draw());
    ui.rerender(draw("third"));
    expect(screen.queryByRole("button", { name: "停止" })).toBeNull();
    ui.rerender(draw("third", "r2"));
    expect(screen.getByRole("button", { name: "停止" })).toBeEnabled();
    ui.rerender(draw("third", "r1", "B"));
    expect(screen.getByRole("button", { name: "停止" })).toBeEnabled();
    ui.unmount();
    const restored = render(draw("returned"));
    expect(screen.queryByRole("button", { name: "停止" })).toBeNull();
    restored.unmount();
    advancePairingEpoch();
    render(draw("new-pair"));
    expect(screen.getByRole("button", { name: "停止" })).toBeEnabled();
    expect(mock.mock.calls.filter(([p]) => p.endsWith("/actions"))).toHaveLength(1);
  }
);

it.each(["cli", "app"])(
  "agy_p4_t29_r2 %s warns for lost persistence only until checked",
  async (form) => {
    const post = vi.fn(async () => {
      throw Error("lost");
    });
    if (form === "app") installApp(post);
    else install(post, { viewId: "stable" });
    const spy = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new DOMException("quota", "QuotaExceededError");
    });
    try {
      render(form === "app" ? appDetail() : detail());
      await submit();
      await screen.findByText(/浏览器无法保存核对记录/);
      fireEvent.click(await screen.findByText("核对送达"));
      await screen.findByText("原会话已确认送达");
      expect(screen.queryByText(/浏览器无法保存核对记录/)).toBeNull();
      expect(post).toHaveBeenCalledTimes(1);
    } finally {
      spy.mockRestore();
    }
  }
);
