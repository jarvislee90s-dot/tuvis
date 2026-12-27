import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, afterAll, beforeAll, it, expect, vi } from "vitest";
import AntigravityDetail from "@/mobile/AntigravityDetail";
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
  hostId: "h",
  sessionId: "s",
  form: "cli",
  binding: "b",
  phase: "idle",
  allowed: ["send"],
};
function detail(id = "s", host = "h", status = "processing") {
  return (
    <AntigravityDetail
      session={
        {
          id,
          agentType: "antigravity",
          form: "cli",
          status,
          pid: 1,
          projectPath: "/tmp",
        } as Session
      }
      expectedHostId={host}
      onBack={() => {}}
    />
  );
}

import * as api from "@/mobile/antigravity/api";
it("agy_p4_t18 restores the queued draft exactly once", () => {
  const a = { text: "新", objectIds: ["a"] },
    b = { text: "旧", objectIds: ["b"] };
  expect(api.restoreDraft(a, b, "keep")).toEqual(a);
  expect(api.restoreDraft(a, b, "replace")).toEqual(b);
  expect(api.restoreDraft(a, b, "append")).toEqual({ text: "新\n旧", objectIds: ["a", "b"] });
});

const row = { itemId: "one", editable: true, summary: "old" };
const page = {
  viewId: "stable",
  hostId: "h",
  sessionId: "s",
  paused: false,
  waiting: true,
  revision: "1",
  items: [row],
  canResume: true,
};
function setup(
  override = {},
  onEdit?: (r: api.OutboxView) => Promise<Response>,
  receipt = "notSent",
  live: () => Partial<api.ControlView> = () => ({})
) {
  const results = new Map<string, api.OutboxView>();
  const posts: Record<string, string>[] = [];
  const queries: URLSearchParams[] = [];
  let token = 0;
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
            ...view,
            binding: undefined,
            phase: "unknown",
            allowed: [],
            reason: "antigravity_read_only",
          },
        },
        messages: [{ seq: 1, role: "user", kind: "user", content: "original" }],
      });
    if (path.includes("/antigravity/view?"))
      return Response.json({
        ...view,
        binding: "b" + token++,
        phase: "busy",
        allowed: ["queue"],
        outbox: { ...page, ...override },
        ...live(),
      });
    if (init?.method === "POST") {
      const req = JSON.parse(String(init.body));
      posts.push(req);
      if (path.endsWith("/actions"))
        return Response.json({
          hostId: "h",
          sessionId: "s",
          actionId: req.actionId,
          state: "queued",
        });
      const result: api.OutboxView = {
        ...page,
        items: [],
        revision: "2",
        actionId: req.actionId,
        kind: req.kind,
        itemId: req.itemId,
        ...(["recover", "takeBack"].includes(req.kind)
          ? { draft: { text: "  original\n", objectIds: ["a", "b"] } }
          : {}),
      };
      results.set(req.actionId, result);
      return onEdit ? onEdit(result) : Response.json(result);
    }
    if (path.includes("/receipt?")) {
      const actionId = url.searchParams.get("action_id");
      if (receipt === "missing") return new Response(null, { status: 404 });
      return Response.json({ hostId: "h", sessionId: "s", actionId, state: receipt });
    }
    if (path.includes("/outbox?")) {
      queries.push(url.searchParams);
      if (url.searchParams.has("cursor"))
        return Response.json({ ...page, items: [{ ...row, itemId: "two", summary: "second" }] });
      return Response.json(results.get(url.searchParams.get("action_id")!));
    }
    throw Error("unexpected");
  });
  vi.stubGlobal("fetch", mock);
  return { posts, queries };
}
const click = async (name: string) => fireEvent.click(await screen.findByRole("button", { name }));
async function type(text: string) {
  // 旧协议用首次控制响应确定物理身份，避免把操作草稿写入取票前的弱读范围。
  await screen.findByRole("textbox");
  await act(async () => {});
  const box = screen.getByRole("textbox");
  fireEvent.change(box, { target: { value: text } });
  return box as HTMLTextAreaElement;
}
it("agy_p4_t18 cancels before POST, appends raw content once", async () => {
  const { posts } = setup();
  render(detail());
  const box = await type("new");
  await click("取回编辑");
  await click("取消");
  expect(posts).toHaveLength(0);
  await click("取回编辑");
  await click("追加");
  await waitFor(() => expect(box.value).toBe("new\n  original\n"));
  expect(posts).toHaveLength(1);
  expect(posts[0]).toMatchObject({ kind: "takeBack", itemId: "one", revision: "1" });
  await screen.findByText(/2 个附件/);
});
it("agy_p4_t18 rechecks even after input changes back", async () => {
  let finish!: () => void;
  setup(
    {},
    (r) =>
      new Promise((resolve) => {
        finish = () => resolve(Response.json(r));
      })
  );
  render(detail());
  const box = await type("new");
  await click("取回编辑");
  await click("替换");
  await type("other");
  await type("new");
  await act(async () => finish());
  expect(box.value).toBe("new");
  await click("替换");
  expect(box.value).toBe("  original\n");
});
it("agy_p4_t18 lost edit only recovers through original GET", async () => {
  const { posts, queries } = setup({}, async () => {
    throw Error("lost");
  });
  render(detail());
  const box = await type("new");
  await click("取回编辑");
  await click("追加");
  await click("核对操作");
  await click("追加");
  expect(box.value).toBe("new\n  original\n");
  expect(posts).toHaveLength(1);
  expect(queries[0].get("action_id")).toBe(posts[0].actionId);
});
it("agy_p4_t18 late edit cannot cross host or pairing", async () => {
  let finish!: () => void;
  const { posts } = setup(
    {},
    (r) =>
      new Promise((resolve) => {
        finish = () => resolve(Response.json(r));
      })
  );
  const ui = render(detail());
  await type("new");
  await click("取回编辑");
  await click("替换");
  ui.rerender(detail("s", "other"));
  await act(async () => finish());
  expect(screen.queryByRole("textbox")).toBeNull();
  act(() => advancePairingEpoch());
  ui.rerender(detail());
  expect(((await screen.findByRole("textbox")) as HTMLTextAreaElement).value).toBe("");
  expect(posts).toHaveLength(1);
});
it("agy_p4_t18 pages and retracts by item without changing draft", async () => {
  const { posts, queries } = setup({ nextCursor: "signed" });
  render(detail());
  const box = await type("new");
  await click("查看更多待发");
  await screen.findByText("second");
  fireEvent.click(screen.getAllByRole("button", { name: "撤回" })[1]);
  await waitFor(() => expect(posts).toHaveLength(1));
  expect(queries[0].get("cursor")).toBe("signed");
  expect(posts[0]).toMatchObject({ kind: "retract", itemId: "two" });
  expect(box.value).toBe("new");
});
it("agy_p4_t18 busy uses queueOnly", async () => {
  const { posts } = setup();
  render(detail());
  await type("message");
  await click("加入待发");
  expect(posts[0]).toMatchObject({ queueOnly: true, kind: "send", text: "message" });
});
it.each([true, false])("agy_p4_t18 controls empty queue paused=%s", async (paused) => {
  const { posts } = setup({ paused, items: [] });
  render(detail());
  await click(paused ? "恢复待发" : "暂停待发");
  expect(posts[0].kind).toBe(paused ? "resume" : "pause");
});
it("agy_p4_t18 distinguishes notSent and unknown", async () => {
  const { posts } = setup({
    reason: "notSent",
    items: [
      { ...row, editable: false, recoverable: true },
      { itemId: "other", editable: false, summary: "" },
    ],
  });
  render(detail());
  await click("恢复未发送草稿");
  await click("替换");
  expect(posts[0].kind).toBe("recover");
  expect(screen.queryByText("撤回")).toBeNull();
});

it("agy_p4_t18 keeps second page and choice across new bindings, never uses old binding", async () => {
  const { posts, queries } = setup({ nextCursor: "signed" });
  render(detail());
  await click("查看更多待发");
  await screen.findByText("second");
  fireEvent.click(screen.getAllByRole("button", { name: "取回编辑" })[1]);
  await act(async () => {
    window.dispatchEvent(new Event("focus"));
  });
  await click("取消");
  await screen.findByText("second");
  fireEvent.click(screen.getAllByRole("button", { name: "取回编辑" })[1]);
  await act(async () => {
    window.dispatchEvent(new Event("focus"));
  });
  await click("追加");
  expect(queries).toHaveLength(1);
  expect(posts).toHaveLength(1);
  expect(posts[0]).toMatchObject({ binding: "b2", itemId: "two" });
});
it("agy_p4_t18 discards stale choices across revisions", async () => {
  const override = { revision: "1" };
  const { posts } = setup(override);
  render(detail());
  await click("取回编辑");
  override.revision = "2";
  await act(async () => {
    window.dispatchEvent(new Event("focus"));
  });
  await screen.findByText("取回编辑");
  expect(screen.queryByText("追加")).toBeNull();
  expect(posts).toHaveLength(0);
});
it("agy_p4_t18 preserves a returned choice after a second refresh and a cleared draft", async () => {
  let finish!: () => void;
  const { posts } = setup(
    {},
    (r) =>
      new Promise((resolve) => {
        finish = () => resolve(Response.json(r));
      })
  );
  render(detail());
  await type("new");
  await click("取回编辑");
  await click("追加");
  await type("");
  await act(async () => finish());
  await act(async () => {
    window.dispatchEvent(new Event("focus"));
  });
  await click("替换");
  expect(((await screen.findByRole("textbox")) as HTMLTextAreaElement).value).toBe("  original\n");
  expect(posts).toHaveLength(1);
});
it("agy_p4_t18 never posts with a missing view identity", async () => {
  setup({ viewId: undefined });
  render(detail());
  await screen.findByText("original");
  expect(screen.queryByText("取回编辑")).toBeNull();
  expect(screen.queryByText("加入待发")).toBeNull();
});

it.each(["viewId", "revision", "actionId", "itemId", "kind"])(
  "agy_p4_t18 ignores a mismatched %s in the returned draft",
  async (field) => {
    const { posts } = setup({}, async (r) => Response.json({ ...r, [field]: "mismatch" }));
    render(detail());
    const box = await type("new");
    await click("取回编辑");
    await click("替换");
    await screen.findByText(/操作结果尚未确认/);
    expect(box.value).toBe("new");
    expect(posts).toHaveLength(1);
  }
);
it("agy_p4_t18 conflicts discard old pages without replay", async () => {
  const { posts } = setup(
    { nextCursor: "signed" },
    async () => new Response(null, { status: 409 })
  );
  render(detail());
  await click("查看更多待发");
  await screen.findByText("second");
  fireEvent.click(screen.getAllByRole("button", { name: "撤回" })[1]);
  await screen.findByText("查看更多待发");
  expect(screen.queryByText("second")).toBeNull();
  expect(posts).toHaveLength(1);
});
it("agy_p4_t18 empty authentication rejection invalidates the active page", async () => {
  const { posts } = setup({}, async () => new Response(null, { status: 403 }));
  render(detail());
  await type("new");
  await click("撤回");
  await waitFor(() => expect(screen.queryByRole("textbox")).toBeNull());
  expect(posts).toHaveLength(1);
});

it.each([409, 403, 404])(
  "agy_p4_t18 preserves ambiguous HTTP %i until an exact GET returns the draft",
  async (status) => {
    const { posts, queries } = setup(
      {},
      async () => Response.json({ error: "antigravity_read_only" }, { status }),
      "missing"
    );
    render(detail());
    const box = await type("new");
    await click("取回编辑");
    await click("替换");
    await screen.findByText(/操作结果尚未确认/);
    expect(screen.queryByText("取回编辑")).toBeNull();
    await click("核对操作");
    await click("追加");
    expect(box.value).toBe("new\n  original\n");
    expect(posts).toHaveLength(1);
    expect(queries[0].get("action_id")).toBe(posts[0].actionId);
  }
);

it("agy_p4_t18 an interrupted edit is checked after returning to the original target", async () => {
  let finish!: () => void;
  const { posts, queries } = setup(
    {},
    (r) =>
      new Promise((resolve) => {
        finish = () => resolve(Response.json(r));
      })
  );
  const ui = render(detail());
  await type("new");
  await click("取回编辑");
  await click("替换");
  ui.rerender(detail("other"));
  await act(async () => finish());
  ui.rerender(detail());
  await screen.findByText(/已取回，请确认/);
  expect(((await screen.findByRole("textbox")) as HTMLTextAreaElement).value).toBe("new");
  await click("追加");
  expect(((await screen.findByRole("textbox")) as HTMLTextAreaElement).value).toBe(
    "new\n  original\n"
  );
  expect(queries[0].get("action_id")).toBe(posts[0].actionId);
  expect(posts).toHaveLength(1);
});
it("agy_p4_t18 a nonempty gateway 403 cannot clear the draft and edit marker", async () => {
  const { posts } = setup({}, async () => new Response("gateway", { status: 403 }), "missing");
  render(detail());
  await type("new");
  await click("取回编辑");
  await click("替换");
  await screen.findByText(/操作结果尚未确认/);
  expect(((await screen.findByRole("textbox")) as HTMLTextAreaElement).value).toBe("new");
  expect(posts).toHaveLength(1);
});

async function focusReader() {
  await act(async () => {
    window.dispatchEvent(new Event("focus"));
  });
}
it("agy_p4_t18_f1 merge locks sending while preserving local typing", async () => {
  let finish!: () => void;
  const { posts } = setup(
    {},
    (r) =>
      new Promise((resolve) => {
        finish = () => resolve(Response.json(r));
      })
  );
  render(detail());
  await type("A");
  await click("取回编辑");
  await click("替换");
  expect(screen.getByText("加入待发")).toBeDisabled();
  await type("changed");
  await type("A");
  await act(async () => finish());
  await screen.findByText(/已取回，请确认/);
  await click("加入待发");
  expect(posts).toHaveLength(1);
  await click("追加");
  expect(await screen.findByRole("textbox")).toHaveValue("A\n  original\n");
});
it("agy_p4_t18_f1 pending send blocks take back but allows pause and same-text new draft", async () => {
  setup();
  const base = fetch;
  let finish!: () => void;
  vi.stubGlobal("fetch", async (path: string, init?: RequestInit) => {
    if (path.endsWith("/actions"))
      return new Promise<Response>((resolve) => {
        finish = async () => resolve(await base(path, init));
      });
    return base(path, init);
  });
  render(detail());
  await type("A");
  await click("加入待发");
  expect(screen.getByText("取回编辑")).toBeDisabled();
  expect(screen.getByText("暂停待发")).toBeEnabled();
  await type("changed");
  await type("A");
  await act(async () => finish());
  expect(await screen.findByRole("textbox")).toHaveValue("A");
});
it("agy_p4_t18_f1 physical generation isolates text and ordered objects", async () => {
  const config = { viewId: "stable" };
  setup(config);
  render(detail());
  await click("取回编辑");
  await click("替换");
  await screen.findByText(/2 个附件/);
  config.viewId = "two";
  await focusReader();
  expect(await screen.findByRole("textbox")).toHaveValue("");
  expect(screen.queryByText(/2 个附件/)).toBeNull();
  config.viewId = "stable";
  await focusReader();
  expect(await screen.findByRole("textbox")).toHaveValue("  original\n");
  await screen.findByText(/2 个附件/);
});
it("agy_p4_t18_f1 gateway body rejection preserves new draft and only checks original edit", async () => {
  let finish!: () => void;
  let denied = false;
  const { queries, posts } = setup(
    {},
    (r) =>
      new Promise((resolve) => {
        finish = () => resolve(Response.json(r));
      })
  );
  const base = fetch;
  vi.stubGlobal("fetch", async (path: string, init?: RequestInit) =>
    denied && path.includes("/session-messages")
      ? new Response("gateway", { status: 403 })
      : base(path, init)
  );
  render(detail());
  await type("A");
  await click("取回编辑");
  await click("替换");
  await type("new");
  denied = true;
  await act(async () => finish());
  await waitFor(() => expect(screen.queryByRole("textbox")).toBeNull());
  denied = false;
  await focusReader();
  expect(await screen.findByRole("textbox")).toHaveValue("new");
  await click("追加");
  expect(queries[0].get("action_id")).toBe(posts[0].actionId);
  expect(posts).toHaveLength(1);
});
it("agy_p4_t18_f1 a direct-only binding cannot inherit a recovered draft", async () => {
  setup();
  let direct = false;
  const base = fetch;
  vi.stubGlobal("fetch", async (path: string, init?: RequestInit) =>
    direct && path.includes("/antigravity/view?")
      ? Response.json({ ...view, viewId: "direct" })
      : base(path, init)
  );
  render(detail("s", "h", "idle"));
  await click("取回编辑");
  await click("替换");
  await screen.findByText(/2 个附件/);
  direct = true;
  await focusReader();
  expect(await screen.findByRole("textbox")).toHaveValue("");
  expect(screen.queryByText(/2 个附件/)).toBeNull();
  expect(screen.getByText("发送")).toBeDisabled();
  direct = false;
  await focusReader();
  expect(await screen.findByRole("textbox")).toHaveValue("  original\n");
});
it("agy_p4_t18_f1 repeated binding refresh keeps physical draft and focus", async () => {
  setup();
  render(detail());
  const box = await type("next");
  box.focus();
  await focusReader();
  expect(await screen.findByRole("textbox")).toBe(box);
  expect(box).toHaveFocus();
  expect(box).toHaveValue("next");
});

it.each(["takeBack", "recover"])(
  "agy_p4_t18_f2 defers %s while sending only the current draft",
  async (kind) => {
    let edit!: () => void, send!: () => void;
    const { posts, queries } = setup(
      kind === "recover"
        ? { reason: "notSent", items: [{ ...row, editable: false, recoverable: true }] }
        : {},
      (r) =>
        new Promise((resolve) => {
          edit = () => resolve(Response.json(r));
        })
    );
    const base = fetch;
    vi.stubGlobal("fetch", async (path: string, init?: RequestInit) =>
      path.endsWith("/actions")
        ? new Promise<Response>((resolve) => {
            send = async () => resolve(await base(path, init));
          })
        : base(path, init)
    );
    const ui = render(detail());
    await type("old");
    await click(kind === "recover" ? "恢复未发送草稿" : "取回编辑");
    await click("追加");
    await type("A");
    await act(async () => edit());
    await click("保留当前稿，稍后合并");
    expect(await screen.findByText("加入待发")).toBeEnabled();
    ui.rerender(detail("other"));
    ui.rerender(detail());
    await click("加入待发");
    expect(screen.getByText("合并已取回的草稿")).toBeDisabled();
    await act(async () => send());
    await click("合并已取回的草稿");
    await click("追加");
    expect(await screen.findByRole("textbox")).toHaveValue("  original\n");
    expect(posts.map((p) => p.kind)).toEqual([kind, "send"]);
    expect(posts[1].text).toBe("A");
    expect(queries.map((q) => q.get("action_id"))).toEqual([posts[0].actionId]);
  }
);

it("agy_p4_t18_f2 release-only status keeps the next device paused", async () => {
  const state = {
    reason: "targetChanged",
    releaseOnly: true,
    paused: false,
    canResume: true,
    revision: "1",
  };
  const { posts } = setup(state, async (r) => {
    Object.assign(state, {
      reason: undefined,
      releaseOnly: false,
      paused: true,
      canResume: false,
      revision: "2",
    });
    return Response.json({ ...r, paused: true });
  });
  render(detail());
  await click("解除阻断并保持暂停");
  await screen.findByText("待发已暂停");
  expect(screen.queryByText("恢复待发")).toBeNull();
  expect(posts.map((p) => p.kind)).toEqual(["resume"]);
});

it("agy_p4_t18_f3 deferred merge coexists with lost send, pause, pages and retract", async () => {
  let finish!: () => void;
  const state = { nextCursor: "signed", paused: false };
  const { posts, queries } = setup(
    state,
    (r) => {
      if (r.kind === "takeBack")
        return new Promise((resolve) => {
          finish = () => resolve(Response.json(r));
        });
      state.paused = r.kind !== "resume";
      return Promise.resolve(Response.json(r));
    },
    "queued"
  );
  const base = fetch;
  vi.stubGlobal("fetch", async (path: string, init?: RequestInit) => {
    const r = await base(path, init);
    if (path.endsWith("/actions")) throw Error("lost");
    return r;
  });
  render(detail());
  await type("first");
  await click("取回编辑");
  await click("替换");
  await type("new");
  await act(async () => finish());
  await click("保留当前稿，稍后合并");
  await click("加入待发");
  await screen.findByText(/结果未知/);
  await click("暂停待发");
  await screen.findByText("待发已暂停");
  await click("查看更多待发");
  await screen.findByText("second");
  fireEvent.click(screen.getAllByRole("button", { name: "撤回" })[1]);
  await click("恢复待发");
  await screen.findByText("暂停待发");
  expect(screen.getByText("合并已取回的草稿")).toBeDisabled();
  await click("核对送达");
  await waitFor(() => expect(screen.getByText("合并已取回的草稿")).toBeEnabled());
  await click("合并已取回的草稿");
  await click("追加");
  expect(await screen.findByRole("textbox")).toHaveValue("  original\n");
  expect(posts.map((p) => p.kind)).toEqual(["takeBack", "send", "pause", "retract", "resume"]);
  expect(queries.filter((q) => q.has("action_id")).map((q) => q.get("action_id"))).toEqual([
    posts[0].actionId,
  ]);
  expect(screen.queryByText("合并已取回的草稿")).toBeNull();
});

it("agy_p4_t20 only identifies editable empty summaries as attachments", async () => {
  setup({
    items: [
      { ...row, summary: "" },
      { itemId: "two", editable: false, summary: "private" },
    ],
  });
  render(detail());
  expect(await screen.findByText("仅附件")).toBeVisible();
  expect(screen.getByText("此项当前无法编辑")).toBeVisible();
  expect(screen.queryByText("private")).toBeNull();
  expect(screen.getAllByRole("button", { name: "取回编辑" })).toHaveLength(1);
});

import { readPendingSlot, writePendingSlot } from "@/mobile/antigravity/pendingDrafts";
import { currentPairingEpoch } from "@/mobile/pairing-epoch";
const runningView: Partial<api.ControlView> = {
  viewId: "stable",
  turn: "t",
  allowed: ["queue", "stop", "attach"],
};
it.each(["unknown", "pending"])(
  "agy_p4_t27_r1 processing identity B %s invalidates A before placeholder",
  async (kind) => {
    let live = runningView;
    const { posts } = setup({}, undefined, "notSent", () => live);
    const upload = vi.spyOn(await import("@/mobile/api"), "uploadAttachment").mockResolvedValue({
      objectId: "one",
      viewId: "stable",
      size: 1,
      path: "/test/private.txt",
      isImage: false,
    });
    try {
      render(detail());
      await type("private text");
      fireEvent.change(screen.getByLabelText("添加附件"), {
        target: { files: [new File(["x"], "private.txt")] },
      });
      await screen.findByRole("button", { name: "移除 private.txt" });
      expect(upload).toHaveBeenCalledTimes(1);
      const empty: Partial<api.ControlView> = {
        phase: "unknown",
        allowed: [],
        binding: undefined,
        outbox: undefined,
      };
      live = {
        ...empty,
        viewId: "B",
        turn: "b",
        ...(kind === "pending"
          ? {
              phase: "blocked",
              pending: {
                id: "p",
                turn: "b",
                revision: "r",
                type: "permission",
                choices: [],
                questions: [],
                summary: "waiting",
              },
            }
          : {}),
      };
      await focusReader();
      expect(screen.queryByDisplayValue("private text")).toBeNull();
      expect(screen.queryByText(/private.txt/)).toBeNull();
      live = empty;
      await focusReader();
      expect(screen.queryByDisplayValue("private text")).toBeNull();
      expect(screen.queryByText(/private.txt/)).toBeNull();
      live = runningView;
      await focusReader();
      expect(await screen.findByRole("textbox")).toHaveValue("private text");
      expect(screen.getByRole("button", { name: "移除 private.txt" })).toBeVisible();
      expect(upload).toHaveBeenCalledTimes(1);
      expect(posts).toHaveLength(0);
    } finally {
      upload.mockRestore();
    }
  }
);
it.each([
  ["暂停待发", "pause"],
  ["恢复待发", "resume"],
  ["撤回", "retract"],
])(
  "agy_p4_t27_r1 %s cancels stop confirmation during request and after lost receipt",
  async (label, kind) => {
    let lose!: () => void;
    const { posts } = setup(
      { paused: kind === "resume" },
      () =>
        new Promise((_, reject) => {
          lose = () => reject(Error("lost"));
        }),
      "missing",
      () => runningView
    );
    render(detail());
    await click("停止");
    const confirm = screen.getByRole("button", { name: "确认停止" });
    await click(label);
    fireEvent.click(confirm);
    expect(posts.map((p) => p.kind)).toEqual([kind]);
    expect(screen.queryByRole("button", { name: "确认停止" })).toBeNull();
    await act(async () => lose());
    await screen.findByText(/操作结果尚未确认/);
    expect(screen.queryByRole("button", { name: /停止/ })).toBeNull();
    expect(posts.map((p) => p.kind)).toEqual([kind]);
  }
);
it("agy_p4_t27_r1 successful stops cannot evict another target draft", () => {
  const key = JSON.stringify([currentPairingEpoch(), "h", "other", "A", "draft"]);
  writePendingSlot(key, { feedback: "private" });
  for (let i = 0; i < 80; i++) {
    const stop = JSON.stringify([currentPairingEpoch(), "h", "s", "B", i, "stop"]);
    writePendingSlot(stop, { kind: "stop", actionId: "a" + i, state: "unknown" });
    writePendingSlot(stop, { actionId: undefined, state: "applied" });
  }
  expect(readPendingSlot(key)?.feedback).toBe("private");
});
it("agy_p4_t27_r1 confirms against current marker even in the same event batch", async () => {
  const { posts } = setup(
    {},
    () => new Promise(() => {}),
    "missing",
    () => runningView
  );
  render(detail());
  await click("停止");
  const confirm = screen.getByRole("button", { name: "确认停止" });
  const pause = screen.getByRole("button", { name: "暂停待发" });
  act(() => {
    pause.click();
    confirm.click();
  });
  expect(posts.map((p) => p.kind)).toEqual(["pause"]);
});

it("agy_p4_t27_r2 explains stopped queue and confirms resume once after lost receipt", async () => {
  const { posts, queries } = setup(
    { reason: "stopped", waiting: true },
    async () => {
      throw Error("lost");
    },
    "missing"
  );
  render(detail());
  await screen.findByText("原回合已停止，请确认恢复待发。");
  await click("恢复待发");
  await screen.findByText(/操作结果尚未确认/);
  await click("核对操作");
  await waitFor(() =>
    expect(queries.some((q) => q.get("action_id") === posts[0].actionId)).toBe(true)
  );
  expect(posts.map((p) => p.kind)).toEqual(["resume"]);
});

it.each([false, true])(
  "agy_p4_t27_r2 stopped state gives no resume instruction when releaseOnly=%s",
  async (releaseOnly) => {
    setup({ reason: "stopped", waiting: true, canResume: releaseOnly, releaseOnly });
    render(detail());
    await screen.findByText("原回合已停止，待发尚未恢复。");
    expect(screen.queryByText("原回合已停止，请确认恢复待发。")).toBeNull();
    expect(screen.queryByRole("button", { name: "恢复待发" })).toBeNull();
    if (releaseOnly)
      expect(screen.getByRole("button", { name: "解除阻断并保持暂停" })).toBeEnabled();
  }
);

it("agy_p4_t27_r3 never infers resume state while in flight or after missing or mismatched receipts", async () => {
  let lose!: () => void;
  let committed: api.OutboxView | undefined;
  const { posts, queries } = setup(
    { reason: "stopped", paused: true },
    (result) =>
      new Promise((_, reject) => {
        lose = () => {
          committed = result;
          reject(Error("lost after commit"));
        };
      }),
    "missing",
    () => (committed ? { outbox: { ...page, paused: false, revision: "2", waiting: true } } : {})
  );
  const check = vi.spyOn(api, "getOutbox");
  try {
    render(detail());
    await click("恢复待发");
    const uncertain = () => {
      expect(screen.getByText("原回合已停止，恢复结果尚未确认。")).toBeVisible();
      expect(screen.queryByText(/待发尚未恢复|待发已恢复|待发已暂停|请确认恢复待发/)).toBeNull();
      expect(screen.queryByRole("button", { name: "恢复待发" })).toBeNull();
    };
    uncertain();
    expect(screen.getByRole("button", { name: "核对操作" })).toBeDisabled();
    await act(async () => lose());
    expect(committed?.paused).toBe(false);
    uncertain();
    check.mockRejectedValueOnce(Error("offline"));
    await click("核对操作");
    await screen.findByText(/操作结果尚未确认/);
    uncertain();
    check.mockResolvedValueOnce({ ...committed!, actionId: "other" });
    await click("核对操作");
    await screen.findByText(/操作结果尚未确认/);
    uncertain();
    await click("核对操作");
    await screen.findByRole("button", { name: "暂停待发" });
    expect(screen.queryByText(/恢复结果尚未确认|待发尚未恢复/)).toBeNull();
    expect(check.mock.calls.map(([, , , params]) => params)).toEqual(
      Array(3).fill({ action_id: posts[0].actionId })
    );
    expect(queries.map((q) => q.get("action_id"))).toEqual([posts[0].actionId]);
    expect(posts.map((p) => p.kind)).toEqual(["resume"]);
  } finally {
    check.mockRestore();
  }
});

it("agy_p4_t28 limits resolved drafts across sessions", async () => {
  const { readPendingSlot, writePendingSlot } = await import("@/mobile/antigravity/pendingDrafts");
  for (let i = 0; i < 70; i++) {
    const key = JSON.stringify([1, "h", String(i)]);
    writePendingSlot(key, { actionId: "a", kind: "steer" });
    if (i) writePendingSlot(key, { actionId: undefined, state: "notSent" });
  }
  expect(readPendingSlot('[1,"h","0"]')?.actionId).toBe("a");
  expect(readPendingSlot('[1,"h","1"]')).toBeUndefined();
});

it.each(["native", "afterStop"] as const)("agy_p4_t28 chooses B on %s", async (path) => {
  const items = ["A", "B", "C"].map((summary) => ({ ...row, summary, itemId: "id-" + summary }));
  const { posts } = setup({ items }, undefined, "unknown", () => ({
    allowed: ["queue", "steer"],
    turn: "t1",
    viewId: "stable",
    steerPath: path,
  }));
  render(detail());
  const choose = async () =>
    fireEvent.click((await screen.findAllByRole("button", { name: "插队" }))[1]);
  await choose();
  await click("取消插队");
  expect(posts).toHaveLength(0);
  await choose();
  await click(path === "native" ? "确认引导当前回合" : "确认打断并发送");
  await waitFor(() => expect(posts).toHaveLength(1));
  expect(posts[0]).toMatchObject({
    kind: "steer",
    path,
    turn: "t1",
    itemId: "id-B",
    revision: "1",
  });
});

it.each(["native", "afterStop"] as const)(
  "agy_p4_t28 checks only the original %s result after losing the ticket",
  async (path) => {
    const { posts } = setup({}, undefined, "unknown", () => ({
      allowed: ["queue", "steer"],
      turn: "t",
      viewId: "stable",
      steerPath: path,
    }));
    const base = globalThis.fetch;
    const queries: string[] = [];
    vi.stubGlobal("fetch", async (url: string, init?: RequestInit) => {
      if (url.includes("/receipt?")) {
        const actionId = new URL(url, "https://example.org").searchParams.get("action_id");
        queries.push(actionId!);
        const stopState = (path === "native") === (queries.length === 1) ? "applied" : undefined;
        return Response.json({
          hostId: "h",
          sessionId: "s",
          actionId,
          state: "applied",
          stopState,
        });
      }
      if (url.includes("/antigravity/view?") && posts.length)
        return Response.json({
          ...view,
          viewId: "stable",
          turn: "new",
          allowed: [],
          binding: undefined,
        });
      return base(url, init);
    });
    render(detail());
    await click("插队");
    await click(path === "native" ? "确认引导当前回合" : "确认打断并发送");
    await click("核对结果");
    await waitFor(() => expect(queries).toHaveLength(1));
    await click("核对结果");
    expect(
      await screen.findByText(path === "native" ? /已引导当前回合/ : /已停止原回合并发送所选消息/)
    ).toBeTruthy();
    expect(posts).toHaveLength(1);
    expect(queries).toEqual([posts[0].actionId, posts[0].actionId]);
  }
);

it("agy_p4_t28 late guidance is shown only with the original action number", async () => {
  let resolve!: (r: Response) => void;
  let next = false;
  const { posts } = setup({}, undefined, "unknown", () => ({
    allowed: ["queue", "steer"],
    turn: next ? "turn2" : "turn1",
    viewId: "stable",
    steerPath: "native",
    outbox: { ...page, revision: next ? "2" : "1", items: next ? [] : [row] },
  }));
  const base = globalThis.fetch;
  vi.stubGlobal("fetch", async (url: string, init?: RequestInit) => {
    if (url.endsWith("/actions")) {
      await base(url, init);
      return new Promise<Response>((r) => {
        resolve = r;
      });
    }
    return base(url, init);
  });
  render(detail());
  await click("插队");
  await click("确认引导当前回合");
  await waitFor(() => expect(posts).toHaveLength(1));
  next = true;
  fireEvent.focus(window);
  await waitFor(() => expect(screen.queryByText("old")).toBeNull());
  await act(async () =>
    resolve(
      Response.json({ hostId: "h", sessionId: "s", actionId: posts[0].actionId, state: "applied" })
    )
  );
  const result = await screen.findByText(/已引导当前回合/);
  expect(result.textContent).toContain(posts[0].actionId.slice(-8));
  expect(posts).toHaveLength(1);
});

const nativeJump = {
  allowed: ["queue", "steer"] as api.ControlView["allowed"],
  turn: "current",
  viewId: "stable",
  steerPath: "native" as const,
};
it("agy_p4_t28_r1 checks elapsed time even before expiry callbacks run", async () => {
  const { posts } = setup({}, undefined, "unknown", () => nativeJump);
  let now = Date.now();
  const clock = vi.spyOn(Date, "now").mockImplementation(() => now);
  try {
    render(detail());
    await click("插队");
    now += 90001;
    await click("确认引导当前回合");
    expect(posts).toHaveLength(0);
    expect(screen.queryByText("确认引导当前回合")).toBeNull();
    fireEvent.focus(window);
    await click("插队");
    now += 89999;
    await click("确认引导当前回合");
    expect(posts).toHaveLength(1);
  } finally {
    clock.mockRestore();
  }
});
it("agy_p4_t28_r1 refreshes the real queue after terminal readback", async () => {
  let settled = false;
  const { posts } = setup({}, undefined, "applied", () => ({
    ...nativeJump,
    outbox: {
      ...page,
      revision: settled ? "2" : "1",
      items: settled ? [{ ...row, itemId: "C", summary: "remaining C" }] : [row],
    },
  }));
  render(detail());
  await click("插队");
  await click("确认引导当前回合");
  await screen.findByText("核对结果");
  settled = true;
  await click("核对结果");
  await screen.findByText("remaining C");
  expect(screen.queryByText("old")).toBeNull();
  expect(posts).toHaveLength(1);
});
it("agy_p4_t28_r1 protects only the unresolved item and keeps pause available", async () => {
  let turn = "current";
  const { posts } = setup(
    { items: [row, { ...row, itemId: "C", summary: "C" }] },
    undefined,
    "unknown",
    () => ({ ...nativeJump, turn })
  );
  render(detail());
  fireEvent.click((await screen.findAllByText("插队"))[0]);
  await click("确认引导当前回合");
  await screen.findByText("核对结果");
  expect((screen.getAllByText("取回编辑")[0] as HTMLButtonElement).disabled).toBe(true);
  expect((screen.getAllByText("撤回")[1] as HTMLButtonElement).disabled).toBe(false);
  turn = "new";
  fireEvent.focus(window);
  await screen.findAllByText("插队");
  await click("暂停待发");
  await waitFor(() => expect(posts.map((p) => p.kind)).toEqual(["steer", "pause"]));
});
it("agy_p4_t28_r1 a second same-item request cannot inherit a rejection", async () => {
  const { posts } = setup({}, undefined, "unknown", () => nativeJump);
  const base = globalThis.fetch;
  vi.stubGlobal("fetch", async (url: string, init?: RequestInit) => {
    const response = await base(url, init);
    if (!url.endsWith("/actions")) return response;
    if (posts.length > 1) throw Error("lost");
    return Response.json({
      hostId: "h",
      sessionId: "s",
      actionId: posts[0].actionId,
      state: "notSent",
    });
  });
  render(detail());
  await click("插队");
  await click("确认引导当前回合");
  await screen.findByText(/插队未执行/);
  await click("插队");
  await click("确认引导当前回合");
  await screen.findByText("核对结果");
  expect(screen.queryByText(/插队未执行/)).toBeNull();
  expect(posts[0].actionId).not.toBe(posts[1].actionId);
});

it("agy_p4_t28_r1 slow ticket responses cannot extend the confirmation lifetime", async () => {
  const { posts } = setup({}, undefined, "unknown", () => nativeJump);
  const base = globalThis.fetch;
  let now = Date.now();
  const clock = vi.spyOn(Date, "now").mockImplementation(() => now);
  try {
    vi.stubGlobal("fetch", async (url: string, init?: RequestInit) => {
      const res = await base(url, init);
      if (url.includes("/antigravity/view?")) now += 5000;
      return res;
    });
    render(detail());
    await click("插队");
    now += 85000;
    await click("确认引导当前回合");
    expect(posts).toHaveLength(0);
  } finally {
    clock.mockRestore();
  }
});
it("agy_p4_t28_r1 unresolved same turn allows pause and unselected withdrawal", async () => {
  const { posts } = setup(
    { items: [row, { ...row, itemId: "C", summary: "C" }] },
    undefined,
    "unknown",
    () => nativeJump
  );
  render(detail());
  fireEvent.click((await screen.findAllByText("插队"))[0]);
  await click("确认引导当前回合");
  await screen.findByText("核对结果");
  expect((screen.getByText("暂停待发") as HTMLButtonElement).disabled).toBe(false);
  fireEvent.click(screen.getAllByText("撤回")[1]);
  await waitFor(() => expect(posts.map((p) => p.kind)).toEqual(["steer", "retract"]));
  expect(posts[1].itemId).toBe("C");
});

it("agy_p4_t28_r2 stops resume synchronously during a hanging stop", async () => {
  const { posts } = setup({ paused: true }, undefined, "unknown", () => ({
    ...nativeJump,
    allowed: ["queue", "stop"],
  }));
  const base = globalThis.fetch;
  let resolve!: (response: Response) => void;
  let signal: AbortSignal | undefined | null;
  vi.stubGlobal("fetch", async (url: string, init?: RequestInit) => {
    const result = await base(url, init);
    if (!url.endsWith("/actions")) return result;
    signal = init?.signal;
    return new Promise<Response>((done) => {
      resolve = done;
    });
  });
  render(detail());
  await click("停止");
  await click("确认停止");
  await waitFor(() => expect(posts).toHaveLength(1));
  expect((screen.getByText("恢复待发") as HTMLButtonElement).disabled).toBe(true);
  expect(screen.getByText(posts[0].actionId.slice(-8))).toBeTruthy();
  fireEvent.click(screen.getByText("恢复待发"));
  expect(posts).toHaveLength(1);
  expect(signal?.aborted).toBe(false);
  await act(async () =>
    resolve(
      Response.json({ hostId: "h", sessionId: "s", actionId: posts[0].actionId, state: "unknown" })
    )
  );
  expect(await screen.findAllByText("核对结果")).toHaveLength(1);
});
it.each(["applied", "notSent"])(
  "agy_p4_t28_r2 retains T1 stop %s after a new view",
  async (state) => {
    let next = false;
    let reads = 0;
    const { posts } = setup({}, undefined, state, () => {
      reads++;
      return {
        ...nativeJump,
        phase: next && state === "notSent" ? "idle" : "busy",
        turn: next ? "T2" : "T1",
        allowed: ["queue", "stop"],
      };
    });
    render(detail());
    await click("停止");
    next = true;
    await click("确认停止");
    await screen.findByText("核对结果");
    const before = reads;
    await click("核对结果");
    await waitFor(() => expect(reads).toBeGreaterThan(before));
    const id = await screen.findByText(posts[0].actionId.slice(-8));
    expect(id.parentElement?.textContent).toContain(
      state === "applied" ? "原会话已确认生效" : "已确认未执行"
    );
    expect(screen.queryByText("核对结果")).toBeNull();
    expect(posts).toHaveLength(1);
  }
);

it("agy_p4_t28_r4 manages an unsettled queue without offering enqueue", async () => {
  const { posts } = setup({}, undefined, undefined, () => ({ allowed: ["manageQueue"] }));
  render(detail());
  await screen.findByText("暂停待发");
  expect(screen.queryByText("加入待发")).toBeNull();
  await click("暂停待发");
  await waitFor(() => expect(posts[0]).toMatchObject({ kind: "pause" }));
});

it.each([
  ["manageQueue", "暂停待发"],
  ["queue", "加入待发"],
  ["none", "original"],
] as const)("agy_p4_t28_r5 header reflects %s", async (permission, ready) => {
  setup({}, undefined, undefined, () => ({ allowed: permission === "none" ? [] : [permission] }));
  render(detail());
  await screen.findByText(ready);
  // R3 Task 23：同一页面只显示一次只读/不可用原因（可操作原因替代笼统只读行）。
  expect(screen.queryByText(/^只读 ·/)).toBeNull();
  if (permission === "none") {
    expect(screen.getByTestId("agy-send-unavailable")).toBeVisible();
  }
  expect(!!screen.queryByText("仅可管理已有待发消息")).toBe(permission === "manageQueue");
});

it("agy_p4_t29 stop keeps one original check through focus and a fresh in-memory page", async () => {
  const { posts } = setup({}, undefined, "missing", () => runningView);
  const mounted = render(detail());
  await click("停止");
  await click("确认停止");
  fireEvent.focusIn(document.body);
  await screen.findByText("核对结果");
  expect(posts).toHaveLength(1);
  const id = posts[0].actionId;
  expect(JSON.stringify(sessionStorage)).toContain(id);
  mounted.unmount();
  (await import("@/mobile/antigravity/pendingDrafts")).clearPendingDrafts();
  render(detail());
  await screen.findByText("核对结果");
  expect(screen.getAllByText("核对结果")).toHaveLength(1);
  await click("核对结果");
  expect(vi.mocked(fetch).mock.calls.some(([url]) => String(url).includes("action_id=" + id))).toBe(
    true
  );
  expect(posts).toHaveLength(1);
});

it("agy_p4_t29 focus during a live stop keeps its response and one prompt check", async () => {
  const { posts } = setup({}, undefined, "missing", () => runningView);
  const original = fetch;
  let resolve!: (value: Response) => void;
  let signal: AbortSignal | undefined;
  vi.stubGlobal("fetch", async (url: string, init?: RequestInit) => {
    if (init?.method === "POST" && url.endsWith("/actions")) {
      signal = init.signal ?? undefined;
      posts.push(JSON.parse(String(init.body)));
      return new Promise<Response>((r) => {
        resolve = r;
      });
    }
    return original(url, init);
  });
  render(detail());
  await click("停止");
  await click("确认停止");
  fireEvent.focusIn(screen.getByRole("textbox"));
  expect(signal?.aborted).toBe(false);
  expect(screen.queryByText("确认停止")).toBeNull();
  await act(async () =>
    resolve(
      Response.json({ hostId: "h", sessionId: "s", actionId: posts[0].actionId, state: "unknown" })
    )
  );
  await screen.findByText("核对结果", {}, { timeout: 900 });
  expect(screen.getAllByText("核对结果")).toHaveLength(1);
  expect(posts).toHaveLength(1);
});

it("agy_p4_t29 checkScope clears old pairing checks only on a verified change", async () => {
  const { confirmCheckScope, remember, recall, prefix, clearAgyMarkers } =
    await import("@/mobile/antigravity/markers");
  clearAgyMarkers();
  const key = prefix + "synthetic";
  const a = "a".repeat(64);
  const b = "b".repeat(64);
  confirmCheckScope(a);
  remember(key, "old-id");
  confirmCheckScope(a);
  confirmCheckScope(undefined);
  confirmCheckScope("dirty");
  expect(recall(key)).toBe("old-id");
  confirmCheckScope(b);
  expect(recall(key)).toBeUndefined();
  expect(JSON.stringify(sessionStorage)).not.toContain("old-id");
});

it.each(["native", "afterStop"] as const)(
  "agy_p4_t29_r1 preserves %s pending ownership across reload",
  async (steerPath) => {
    let turn = "current";
    const { posts } = setup({ waiting: false }, undefined, "unknown", () => ({
      ...nativeJump,
      allowed: ["queue", "steer", "stop"],
      turn,
      steerPath,
    }));
    render(detail());
    await click("插队");
    await click(steerPath === "native" ? "确认引导当前回合" : "确认打断并发送");
    await screen.findByText("核对结果");
    cleanup();
    (await import("@/mobile/antigravity/pendingDrafts")).clearPendingDrafts();
    render(detail());
    await screen.findByText("核对结果");
    expect(screen.queryByText("插队")).toBeNull();
    expect(screen.queryByText("停止")).toBeNull();
    for (const name of ["取回编辑", "撤回", "恢复待发"])
      expect(screen.getByText(name)).toHaveProperty("disabled", true);
    await click("核对结果");
    expect(
      vi
        .mocked(fetch)
        .mock.calls.some(([url]) => String(url).includes("action_id=" + posts[0].actionId))
    ).toBe(true);
    turn = "next";
    fireEvent.focus(window);
    await screen.findByText("插队");
    expect(posts).toHaveLength(1);
  }
);

it.each(["403", "success", "timeout"])(
  "agy_p4_t29_r1 old stop %s cannot affect renewed pairing",
  async (outcome) => {
    const { posts } = setup({}, undefined, "missing", () => runningView);
    const original = fetch;
    let signal: AbortSignal | undefined;
    let release!: (r: Response) => void;
    let late!: () => void;
    const timer = window.setTimeout.bind(window);
    const spy = vi.spyOn(window, "setTimeout").mockImplementation(((
      f: TimerHandler,
      ms?: number,
      ...args: unknown[]
    ) => {
      if (ms === 15000 && typeof f === "function") late = () => f();
      return timer(f, ms, ...args);
    }) as typeof window.setTimeout);
    try {
      vi.stubGlobal("fetch", async (url: string, init?: RequestInit) => {
        if (init?.method === "POST" && !signal) {
          signal = init.signal ?? undefined;
          posts.push(JSON.parse(String(init.body)));
          return new Promise<Response>((r) => {
            release = r;
          });
        }
        return original(url, init);
      });
      render(detail());
      await click("停止");
      await click("确认停止");
      const timeout = late;
      const old = JSON.stringify([currentPairingEpoch(), "h", "s", "stable", "t", "stop"]);
      act(() => {
        advancePairingEpoch();
      });
      cleanup();
      render(detail());
      await click("停止");
      await click("确认停止");
      await screen.findByText("核对结果");
      await act(async () => {
        if (outcome === "timeout") timeout();
        else
          release(
            outcome === "403"
              ? new Response(null, { status: 403 })
              : Response.json({
                  hostId: "h",
                  sessionId: "s",
                  actionId: posts[0].actionId,
                  state: "applied",
                })
          );
      });
      expect(signal?.aborted).toBe(true);
      expect(readPendingSlot(old)).toBeUndefined();
      expect(JSON.stringify(sessionStorage)).toContain(posts[1].actionId);
      expect(screen.getAllByText("核对结果")).toHaveLength(1);
    } finally {
      spy.mockRestore();
    }
  }
);

it.each(["corrupt", "full"])(
  "agy_p4_t29_r1 %s storage preserves old and fresh checks",
  async (scenario) => {
    const { clearPendingDrafts } = await import("@/mobile/antigravity/pendingDrafts");
    const slot = JSON.stringify([currentPairingEpoch(), "h", "s", "stable", "prior", "stop"]);
    const first = crypto.randomUUID();
    writePendingSlot(slot, { kind: "stop", actionId: first, state: "unknown" });
    const name = Object.keys(sessionStorage).find(
      (k) => k.startsWith("tuvis.agy.check.decision.") && sessionStorage.getItem(k)?.includes(first)
    )!;
    if (scenario === "corrupt") sessionStorage.setItem(name, "{");
    else
      for (let i = 1; i < 64; i++)
        writePendingSlot(
          JSON.stringify([currentPairingEpoch(), "h", "s", "stable", "prior" + i, "stop"]),
          { kind: "stop", actionId: crypto.randomUUID(), state: "unknown" }
        );
    clearPendingDrafts();
    const { posts } = setup({}, undefined, "missing", () => runningView);
    render(detail());
    await click("停止");
    await click("确认停止");
    await waitFor(() => expect(posts).toHaveLength(1));
    cleanup();
    clearPendingDrafts();
    render(detail());
    await screen.findAllByText(posts[0].actionId.slice(-8));
    if (scenario === "full") await screen.findByText(first.slice(-8));
    expect(posts).toHaveLength(1);
  }
);

it("agy_p4_t29_r1 malformed prior scope never clears a valid check", async () => {
  const { clearAgyMarkers, confirmCheckScope, prefix, remember, recall } =
    await import("@/mobile/antigravity/markers");
  clearAgyMarkers();
  remember(prefix + "valid", "old-id");
  sessionStorage.setItem(prefix + "scope", "bad");
  confirmCheckScope("c".repeat(64));
  expect(recall(prefix + "valid")).toBe("old-id");
});

it("agy_p4_t29_r1 quota failures keep the live check and explain the reload limit", async () => {
  const { posts } = setup({}, undefined, "missing", () => runningView);
  const old = Storage.prototype.setItem;
  const spy = vi.spyOn(Storage.prototype, "setItem").mockImplementation(function (
    this: Storage,
    k,
    v
  ) {
    if (k.startsWith("tuvis.agy.check.decision."))
      throw new DOMException("quota", "QuotaExceededError");
    return old.call(this, k, v);
  });
  try {
    render(detail());
    await click("停止");
    await click("确认停止");
    await screen.findByText(/浏览器无法保存核对记录/);
    await click("核对结果");
    expect(posts).toHaveLength(1);
  } finally {
    spy.mockRestore();
  }
});

it("agy_p4_t29_r1 old list format checks the same steering target", async () => {
  const { posts } = setup({}, undefined, "unknown", () => nativeJump);
  render(detail());
  await click("插队");
  await click("确认引导当前回合");
  await screen.findByText("核对结果");
  cleanup();
  const name = Object.keys(sessionStorage).find((k) => k.endsWith("." + posts[0].actionId))!;
  const row = JSON.parse(sessionStorage.getItem(name)!)[0].slice(0, 4);
  sessionStorage.removeItem(name);
  sessionStorage.setItem(name.slice(0, -37), JSON.stringify([row]));
  (await import("@/mobile/antigravity/pendingDrafts")).clearPendingDrafts();
  render(detail());
  await screen.findByText("核对结果");
  expect(screen.queryByText("插队")).toBeNull();
  expect(screen.getByText("撤回")).toHaveProperty("disabled", true);
  expect(posts).toHaveLength(1);
});

it("agy_p4_t29_r2 old steering migration survives revision-only change", async () => {
  const override = { revision: "1" };
  const { posts } = setup(override, undefined, "unknown", () => nativeJump);
  const { clearPendingDrafts } = await import("@/mobile/antigravity/pendingDrafts");
  render(detail());
  await click("插队");
  await click("确认引导当前回合");
  await screen.findByText("核对结果");
  cleanup();
  const name = Object.keys(sessionStorage).find((k) => k.endsWith("." + posts[0].actionId))!;
  const row = JSON.parse(sessionStorage.getItem(name)!)[0].slice(0, 4);
  sessionStorage.removeItem(name);
  sessionStorage.setItem(name.slice(0, -37), JSON.stringify([row]));
  clearPendingDrafts();
  render(detail());
  await click("核对结果");
  await waitFor(() => expect(sessionStorage.getItem(name)).toBeTruthy());
  cleanup();
  clearPendingDrafts();
  override.revision = "2";
  render(detail());
  await screen.findByText("核对结果");
  expect(screen.getAllByText("核对结果")).toHaveLength(1);
  expect(screen.queryByText("插队")).toBeNull();
  expect(screen.getByText("撤回")).toHaveProperty("disabled", true);
  expect(posts).toHaveLength(1);
});
it("agy_p4_t29_r2 warns only on the original window after a pause loses storage", async () => {
  let id = "stable";
  const { posts } = setup(
    {},
    async () => {
      throw Error("lost");
    },
    "missing",
    () => ({ viewId: id, outbox: { ...page, viewId: id } })
  );
  const spy = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
    throw new DOMException("quota", "QuotaExceededError");
  });
  try {
    render(detail());
    await click("暂停待发");
    await screen.findByText(/浏览器无法保存核对记录/);
    cleanup();
    id = "other";
    render(detail());
    await screen.findByText("暂停待发");
    expect(screen.queryByText(/浏览器无法保存核对记录/)).toBeNull();
    cleanup();
    id = "stable";
    render(detail());
    await screen.findByText(/浏览器无法保存核对记录/);
    expect(posts).toHaveLength(1);
  } finally {
    spy.mockRestore();
  }
});

it("agy_p4_t29_r2 deferred merge warning survives until the original edit is read", async () => {
  let finish!: () => void;
  const { posts, queries } = setup(
    {},
    (r) =>
      new Promise((resolve) => {
        finish = () => resolve(Response.json(r));
      })
  );
  render(detail());
  await type("old");
  await click("取回编辑");
  await click("追加");
  await type("new");
  await act(async () => finish());
  const original = Storage.prototype.setItem;
  const spy = vi.spyOn(Storage.prototype, "setItem").mockImplementation(function (
    this: Storage,
    key,
    value
  ) {
    if (key.includes('"deferred"')) throw new DOMException("quota", "QuotaExceededError");
    return original.call(this, key, value);
  });
  try {
    await click("保留当前稿，稍后合并");
    await screen.findByText(/浏览器无法保存核对记录/);
    await click("合并已取回的草稿");
    await click("追加");
    expect(queries.map((q) => q.get("action_id"))).toEqual([posts[0].actionId]);
    expect(posts).toHaveLength(1);
    expect(screen.queryByText(/浏览器无法保存核对记录/)).toBeNull();
  } finally {
    spy.mockRestore();
  }
});

it.each(["quota", "remove"])(
  "agy_p4_t29_r3 deferred %s keeps one durable recovery through reload",
  async (fault) => {
    let finish!: () => void;
    const { posts, queries } = setup(
      {},
      (r) =>
        new Promise((resolve) => {
          finish = () => resolve(Response.json(r));
        })
    );
    render(detail());
    await type("draft");
    await click("取回编辑");
    await click("追加");
    await type("keep me");
    await act(async () => finish());
    const set = Storage.prototype.setItem;
    const remove = Storage.prototype.removeItem;
    const spy = vi.spyOn(Storage.prototype, "setItem").mockImplementation(function (
      this: Storage,
      k,
      v
    ) {
      if (fault === "quota" && k.includes('"deferred"'))
        throw new DOMException("quota", "QuotaExceededError");
      return set.call(this, k, v);
    });
    const del = vi.spyOn(Storage.prototype, "removeItem").mockImplementation(function (
      this: Storage,
      k
    ) {
      if (fault === "remove" && k.includes('"outbox"')) throw new Error("denied");
      return remove.call(this, k);
    });
    try {
      await click("保留当前稿，稍后合并");
      const saved = Object.entries(sessionStorage);
      expect(JSON.stringify(saved)).toContain(posts[0].actionId);
      cleanup();
      (await import("@/mobile/antigravity/markers")).clearAgyMarkers();
      for (const [k, v] of saved) set.call(sessionStorage, k, v);
      render(detail());
      await screen.findByText("合并已取回的草稿");
      expect(queries).toHaveLength(0);
      const box = await type("new draft");
      await click("合并已取回的草稿");
      await screen.findByText("追加");
      expect(box.value).toBe("new draft");
      await click("追加");
      expect(box.value).toBe("new draft\n  original\n");
      expect(queries.map((q) => q.get("action_id"))).toEqual([posts[0].actionId]);
      expect(posts).toHaveLength(1);
      expect(JSON.stringify(sessionStorage)).not.toContain(posts[0].actionId);
      expect(screen.queryByText(/浏览器无法保存核对记录/)).toBeNull();
    } finally {
      spy.mockRestore();
      del.mockRestore();
    }
  }
);

it.each(["live", "reload", "blocked"])(
  "agy_p4_t29_r4 deferred %s keeps one durable recovery through reload",
  async (fault) => {
    let finish!: () => void;
    const { posts, queries } = setup(
      {
        waiting: false,
        items: [row, { itemId: "two", summary: "copy", editable: false, recoverable: true }],
      },
      (r) =>
        new Promise((resolve) => {
          finish = () => resolve(Response.json(r));
        })
    );
    render(detail());
    await type("draft");
    await click("取回编辑");
    await click("追加");
    await type("keep me");
    await act(async () => finish());
    const set = Storage.prototype.setItem;
    const remove = Storage.prototype.removeItem;
    const spy = vi.spyOn(Storage.prototype, "setItem").mockImplementation(function (
      this: Storage,
      k,
      v
    ) {
      if (k.includes(fault === "blocked" ? '"deferred"' : '"outbox"'))
        throw new DOMException("quota", "QuotaExceededError");
      return set.call(this, k, v);
    });
    const del = vi.spyOn(Storage.prototype, "removeItem").mockImplementation(function (
      this: Storage,
      k
    ) {
      if (fault !== "blocked" && k.includes('"outbox"')) throw new Error("denied");
      return remove.call(this, k);
    });
    try {
      await click("保留当前稿，稍后合并");
      const saved = Object.entries(sessionStorage);
      expect(JSON.stringify(saved)).toContain(posts[0].actionId);
      if (fault !== "blocked")
        expect(saved.filter(([, v]) => v.includes(posts[0].actionId))).toHaveLength(2);
      if (fault === "reload") {
        cleanup();
        (await import("@/mobile/antigravity/markers")).clearAgyMarkers();
        for (const [k, v] of saved) set.call(sessionStorage, k, v);
        render(detail());
      }
      await screen.findByText("合并已取回的草稿");
      expect(screen.getAllByText("合并已取回的草稿")).toHaveLength(1);
      expect(queries).toHaveLength(0);
      expect(screen.getByText("恢复待发")).toBeDisabled();
      expect(screen.getByText("放弃未发送副本")).toBeDisabled();
      expect(screen.getByText("暂停待发")).toBeDisabled();
      expect(screen.getByText("撤回")).toBeDisabled();
      expect(screen.getByText(/请先合并已取回的草稿/)).toBeTruthy();
      const box = await type("new draft");
      await click("合并已取回的草稿");
      await screen.findByText("追加");
      spy.mockRestore();
      del.mockRestore();
      expect(box.value).toBe("new draft");
      await click("追加");
      expect(box.value).toBe("new draft\n  original\n");
      expect(queries.map((q) => q.get("action_id"))).toEqual([posts[0].actionId]);
      expect(posts).toHaveLength(1);
      expect(screen.getByText("恢复待发")).toBeEnabled();
      expect(screen.getByText("放弃未发送副本")).toBeEnabled();
      expect(screen.getByText("暂停待发")).toBeEnabled();
      expect(screen.getByText("撤回")).toBeEnabled();
      expect(JSON.stringify(sessionStorage)).not.toContain(posts[0].actionId);
      expect(screen.queryByText(/浏览器无法保存核对记录/)).toBeNull();
    } finally {
      spy.mockRestore();
      del.mockRestore();
    }
  }
);

it.each(["distinct", "damaged"])(
  "agy_p4_t29_r4 %s deferred marker cannot hide an unresolved edit",
  async (scenario) => {
    const { posts, queries } = setup();
    const { prefix } = await import("@/mobile/antigravity/markers");
    const key = (kind: string) => prefix + JSON.stringify(["h", "s", "cli", kind, "stable"]);
    const saved = { kind: "takeBack", actionId: crypto.randomUUID(), revision: "1", itemId: "one" };
    const other =
      scenario === "distinct"
        ? { ...saved, actionId: crypto.randomUUID(), deferred: true }
        : { actionId: saved.actionId };
    sessionStorage.setItem(key("outbox"), JSON.stringify(saved));
    sessionStorage.setItem(key("deferred"), JSON.stringify(other));
    render(detail());
    await waitFor(() => expect(queries.map((q) => q.get("action_id"))).toEqual([saved.actionId]));
    expect(sessionStorage.getItem(key("outbox"))).toBe(JSON.stringify(saved));
    expect(sessionStorage.getItem(key("deferred"))).toBe(JSON.stringify(other));
    expect(posts).toHaveLength(0);
  }
);

it.each(["edit", "both", "deferred", "live", "remount"])(
  "agy_p4_t29_r5 retires %s after append despite persistent failures",
  async (fault) => {
    let finish!: () => void;
    const { posts, queries } = setup(
      {
        waiting: false,
        items: [row, { itemId: "two", summary: "copy", editable: false, recoverable: true }],
      },
      (r) =>
        new Promise((resolve) => {
          finish = () => resolve(Response.json(r));
        })
    );
    render(detail());
    await type("draft");
    await click("取回编辑");
    await click("追加");
    await type("keep me");
    await act(async () => finish());
    const set = Storage.prototype.setItem;
    const remove = Storage.prototype.removeItem;

    let merging = false;
    const denied = (k: string) =>
      (fault !== "deferred" && k.includes('"outbox"')) ||
      (fault !== "edit" && merging && k.includes('"deferred"'));
    const spy = vi.spyOn(Storage.prototype, "setItem").mockImplementation(function (
      this: Storage,
      k,
      v
    ) {
      if (denied(k)) throw new Error("blocked");
      set.call(this, k, v);
    });
    const del = vi.spyOn(Storage.prototype, "removeItem").mockImplementation(function (
      this: Storage,
      k
    ) {
      if (denied(k)) throw new Error("blocked");
      remove.call(this, k);
    });
    try {
      await click("保留当前稿，稍后合并");
      merging = true;
      await click("合并已取回的草稿");
      await click("追加");
      expect(((await screen.findByRole("textbox")) as HTMLTextAreaElement).value).toBe(
        "keep me\n  original\n"
      );
      expect(JSON.stringify(sessionStorage)).toContain(posts[0].actionId);
      if (fault !== "live") {
        cleanup();
        render(detail());
      }
      await screen.findByText("暂停待发");
      expect(screen.queryByText("合并已取回的草稿")).toBeNull();
      expect(queries).toHaveLength(1);
    } finally {
      spy.mockRestore();
      del.mockRestore();
    }
    if (fault === "remount") {
      cleanup();
      render(detail());
      await screen.findByText("暂停待发");
      expect(screen.queryByText("追加")).toBeNull();
      expect(screen.queryByText("合并已取回的草稿")).toBeNull();
      expect(JSON.stringify(sessionStorage)).not.toContain(posts[0].actionId);
    }
    await click("暂停待发");
    await waitFor(() => expect(posts).toHaveLength(2));
    expect(posts[1].actionId).not.toBe(posts[0].actionId);
    expect(queries.map((q) => q.get("action_id"))).toEqual([posts[0].actionId]);
    expect(JSON.stringify(sessionStorage)).not.toContain(posts[0].actionId);
    await act(async () => finish());
  }
);

it.each(["id", "item", "revision", "damaged", "kind"])(
  "agy_p4_t29_r5 cleanup preserves replacement %s",
  async (scenario) => {
    const { prefix, finishDeferred, retryRetired, recall, releaseEditSlot } =
      await import("@/mobile/antigravity/markers");
    const key = prefix + "original",
      dest = prefix + "destination",
      other = prefix + "another";
    const op = { actionId: crypto.randomUUID(), itemId: "one", kind: "recover", revision: "1" };
    const value = JSON.stringify({ ...op, deferred: true });
    for (const slot of [key, dest, other]) sessionStorage.setItem(slot, value);
    const del = vi.spyOn(Storage.prototype, "removeItem").mockImplementation(() => {
      throw new Error("blocked");
    });
    const set = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new Error("blocked");
    });
    try {
      releaseEditSlot(key, op.actionId);
      finishDeferred(key, dest, op);
      expect(recall(key)).toBeUndefined();
      expect(recall(dest)).toBeUndefined();
      expect(recall(other)).toBe(value);
    } finally {
      del.mockRestore();
      set.mockRestore();
    }
    const replacement =
      scenario === "damaged"
        ? "{"
        : JSON.stringify({
            ...op,
            deferred: true,
            ...{
              id: { actionId: crypto.randomUUID() },
              item: { itemId: "two" },
              revision: { revision: "2" },
              kind: { kind: "takeBack" },
            }[scenario],
          });
    sessionStorage.setItem(key, replacement);
    sessionStorage.setItem(dest, replacement);
    expect(recall(key)).toBe(replacement);
    expect(recall(dest)).toBe(replacement);
    retryRetired(key, dest, other);
    for (const slot of [key, dest]) expect(sessionStorage.getItem(slot)).toBe(replacement);
    expect(sessionStorage.getItem(other)).toBe(value);
  }
);

it("agy_p4_t30_chain keeps A retired through B and allows C while storage is blocked", async () => {
  const queue = {
    ...page,
    waiting: false,
    items: ["A", "B", "C"].map((itemId) => ({ ...row, itemId, summary: itemId })),
  };
  let finish!: () => void;
  const { posts, queries } = setup(
    queue,
    (r) =>
      new Promise((resolve) => {
        finish = () => {
          queue.items = queue.items.slice(1);
          queue.revision = String(Number(queue.revision) + 1);
          Object.assign(r, queue, { draft: { text: "returned " + r.itemId, objectIds: [] } });
          resolve(Response.json(r));
        };
      })
  );
  render(detail());
  const box = await type("draft");
  let blocked = false;
  const set = Storage.prototype.setItem,
    remove = Storage.prototype.removeItem;
  const deny = (k: string) => {
    if (blocked && k.includes('"deferred"')) throw new Error("blocked");
  };
  const spy = vi.spyOn(Storage.prototype, "setItem").mockImplementation(function (
    this: Storage,
    k,
    v
  ) {
    deny(k);
    set.call(this, k, v);
  });
  const del = vi.spyOn(Storage.prototype, "removeItem").mockImplementation(function (
    this: Storage,
    k
  ) {
    deny(k);
    remove.call(this, k);
  });
  try {
    let expected = "draft";
    for (const id of ["A", "B"]) {
      fireEvent.click((await screen.findAllByRole("button", { name: "取回编辑" }))[0]);
      await click("追加");
      expected += " new " + id;
      await type(expected);
      await act(async () => finish());
      await click("保留当前稿，稍后合并");
      blocked = true;
      await click("合并已取回的草稿");
      await click("追加");
      expected += "\nreturned " + id;
      expect(box.value).toBe(expected);
    }
    expect(JSON.stringify(sessionStorage)).toContain(posts[0].actionId);
    cleanup();
    render(detail());
    await screen.findByText("暂停待发");
    expect(screen.queryByText("合并已取回的草稿")).toBeNull();
    await click("取回编辑");
    await click("取消");
  } finally {
    spy.mockRestore();
    del.mockRestore();
  }
  cleanup();
  render(detail());
  await screen.findByText("暂停待发");
  expect(JSON.stringify(sessionStorage)).not.toContain(posts[0].actionId);
  expect(posts.map((p) => [p.kind, p.itemId, p.revision])).toEqual([
    ["takeBack", "A", "1"],
    ["takeBack", "B", "2"],
  ]);
  expect(queries.map((q) => q.get("action_id"))).toEqual(posts.map((p) => p.actionId));
});

it.each(["original", "replacement", "damaged"])(
  "agy_p4_t30_chain retry rechecks %s after two unreadable retirements",
  async (scenario) => {
    const { prefix, finishDeferred, retryRetired, recall } =
      await import("@/mobile/antigravity/markers");
    const key = prefix + "edit",
      dest = prefix + "deferred";
    const a = { kind: "takeBack", itemId: "A", revision: "1", actionId: crypto.randomUUID() };
    const raw = JSON.stringify({ ...a, deferred: true });
    sessionStorage.setItem(dest, raw);
    const get = vi.spyOn(Storage.prototype, "getItem").mockImplementation(() => {
      throw new Error("blocked");
    });
    try {
      finishDeferred(key, dest, a);
      finishDeferred(key, dest, {
        ...a,
        itemId: "B",
        revision: "2",
        actionId: crypto.randomUUID(),
      });
    } finally {
      get.mockRestore();
    }
    expect(recall(dest)).toBeUndefined();
    const replacement =
      scenario === "damaged"
        ? "{"
        : JSON.stringify({ ...a, deferred: true, actionId: crypto.randomUUID() });
    if (scenario !== "original") sessionStorage.setItem(dest, replacement);
    retryRetired(dest);
    expect(sessionStorage.getItem(dest)).toBe(scenario === "original" ? null : replacement);
  }
);
