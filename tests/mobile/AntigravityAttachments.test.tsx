import { it, expect } from "vitest";
import { readyIds, attachmentMarkup, type PendingAttachment } from "../../src/mobile/attachments";
it("agy_p4_t20 refuses partial uploads", () => {
  const f: PendingAttachment = {
    id: "u",
    name: "图.png",
    isImage: true,
    status: "ready",
    path: "/a.png",
    objectId: "o1",
  };
  expect(readyIds([f])).toEqual(["o1"]);
  for (const status of ["failed", "uploading"] as const)
    expect(readyIds([f, { ...f, id: "v", status }])).toBeNull();
  expect(readyIds([{ ...f, objectId: undefined }])).toBeNull();
  expect(attachmentMarkup([f])).toBe('<image path="/a.png">');
});

import Composer from "@/mobile/antigravity/Composer";
import { cliIntent, type ControlView } from "@/mobile/antigravity/api";
import { cleanup, act, screen, render, fireEvent, waitFor } from "@testing-library/react";
import { afterEach, vi, beforeAll, afterAll } from "vitest";
import { pinZhNavigator } from "./pinZhNavigator";
import { advancePairingEpoch } from "@/mobile/pairing-epoch";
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
const view: ControlView = {
  hostId: "test-host",
  sessionId: "agy:cli:100:17:a",
  form: "cli",
  viewId: "A",
  binding: "ticket",
  allowed: ["send", "attach"],
  phase: "idle",
};
function editor(overrides: Partial<ControlView> = {}) {
  return <Composer view={{ ...view, ...overrides }} refresh={() => {}} />;
}
it("agy_p4_t20 isolates physical drafts and denies legacy or conflicting identity", () => {
  const ui = render(editor());
  const type = (text: string) =>
    fireEvent.change(screen.getByRole("textbox"), { target: { value: text } });
  type("A");
  ui.rerender(editor({ binding: "rotated" }));
  expect(screen.getByRole("textbox")).toHaveValue("A");
  ui.rerender(editor({ viewId: "B" }));
  expect(screen.getByRole("textbox")).toHaveValue("");
  type("B");
  ui.rerender(editor());
  expect(screen.getByRole("textbox")).toHaveValue("A");
  expect(cliIntent({ ...view, viewId: undefined })).toBeNull();
  expect(cliIntent({ ...view, outbox: { viewId: "other" } as ControlView["outbox"] })).toBeNull();
});
class Xhr {
  static sent: Xhr[] = [];
  upload = {};
  responseText = "";
  status = 200;
  url = "";
  headers: Record<string, string> = {};
  open(_: string, url: string) {
    this.url = url;
  }
  setRequestHeader(k: string, v: string) {
    this.headers[k] = v;
  }
  send() {
    Xhr.sent.push(this);
  }
  abort() {
    this.onabort?.();
  }
  onabort?: () => void;
  onload?: () => void;
  finish(id: string, image = false, viewId = "A") {
    this.responseText = JSON.stringify({
      size: 1,
      path: "/test/" + id,
      objectId: id,
      viewId,
      isImage: image,
    });
    this.onload?.();
  }
}
function start() {
  Xhr.sent = [];
  vi.stubGlobal("XMLHttpRequest", Xhr);
  const post = vi.fn(async (_: string, init: RequestInit) => {
    const a = JSON.parse(String(init.body));
    return Response.json({
      hostId: view.hostId,
      sessionId: view.sessionId,
      actionId: a.actionId,
      state: "applied",
    });
  });
  vi.stubGlobal("fetch", post);
  const ui = render(editor());
  const select = (...names: string[]) =>
    fireEvent.change(screen.getByLabelText("添加附件"), {
      target: { files: names.map((n) => new File(["a"], n)) },
    });
  return { ui, post, select };
}
it.each([
  [true, false],
  [false, false],
  [true, true],
  [false, true],
])("agy_p4_t20 uploads and renders %s %s", async (image, text) => {
  const { post, select } = start();
  if (text) fireEvent.change(screen.getByRole("textbox"), { target: { value: "原文" } });
  select("test", "second");
  const button = screen.getByRole("button", { name: "发送" });
  expect(button).toBeDisabled();
  const [a, b] = Xhr.sent;
  expect(a.url).toContain("interaction_route=antigravity_cli");
  expect(a.headers["x-antigravity-expected-binding"]).toBe("ticket");
  await act(async () => b.finish("b"));
  expect(button).toBeDisabled();
  await act(async () => a.finish("a", image));
  fireEvent.click(button);
  await waitFor(() => expect(post).toHaveBeenCalledTimes(1));
  expect(JSON.parse(String(post.mock.calls[0][1].body))).toMatchObject({
    text: text ? "原文" : "",
    objectIds: ["a", "b"],
  });
});
it("agy_p4_t20 late responses never replace a removed slot or switched draft", async () => {
  const { ui, select, post } = start();
  select("one");
  fireEvent.click(screen.getByRole("button", { name: "移除 one" }));
  select("two");
  await act(async () => Xhr.sent[0].finish("stale"));
  ui.rerender(editor({ viewId: "B" }));
  await act(async () => Xhr.sent[1].finish("late"));
  expect(screen.queryByText(/late|stale/)).toBeNull();
  expect(screen.getByRole("button", { name: "发送" })).toBeDisabled();
  ui.rerender(editor());
  expect(screen.getByText(/重新选择/)).toBeVisible();
  expect(post).not.toHaveBeenCalled();
});
it("agy_p4_t20 accounts for UTF8 and markup bytes", async () => {
  const { select } = start();
  select("file");
  await act(async () => Xhr.sent[0].finish("a"));
  const limit = 32768 - '\n<file path="/test/a">'.length;
  const text = "界".repeat(Math.floor(limit / 3)) + "a".repeat(limit % 3);
  const box = screen.getByRole("textbox");
  fireEvent.change(box, { target: { value: text } });
  expect(screen.getByRole("button", { name: "发送" })).toBeEnabled();
  fireEvent.change(box, { target: { value: text + "z" } });
  expect(screen.getByRole("alert")).toHaveTextContent("32 KiB");
  expect(screen.getByRole("button", { name: "发送" })).toBeDisabled();
});
it("agy_p4_t20 limits outstanding writes and allows cancelling a waiting slot", async () => {
  const { select } = start();
  select("one", "two", "three");
  expect(Xhr.sent).toHaveLength(2);
  fireEvent.click(screen.getByRole("button", { name: "移除 three" }));
  await act(async () => Xhr.sent[0].finish("one"));
  expect(Xhr.sent).toHaveLength(2);
});
it("agy_p4_t20 warns when the host could not exclude the upload from Git", async () => {
  const { select } = start();
  select("one");
  const x = Xhr.sent[0];
  x.responseText = JSON.stringify({
    size: 1,
    path: "/a",
    isImage: false,
    objectId: "o1",
    viewId: "A",
    excludeWarning: "private",
  });
  await act(async () => x.onload?.());
  expect(screen.getByText(/Git/)).toBeVisible();
  expect(screen.queryByText("private")).toBeNull();
});

it("agy_p4_t20 rechecks rejected attachment once and marks the exact item", async () => {
  const { select } = start();
  let actionId = "";
  const fetch = vi.fn(async (path: string, init: RequestInit) => {
    if (path.endsWith("/actions")) {
      actionId = JSON.parse(String(init.body)).actionId;
      return Response.json({ error: "stale" }, { status: 409 });
    }
    return Response.json({
      hostId: view.hostId,
      sessionId: view.sessionId,
      actionId,
      state: "notSent",
      invalidAttachment: 1,
    });
  });
  vi.stubGlobal("fetch", fetch);
  select("a", "b");
  await act(async () => {
    Xhr.sent[0].finish("a");
    Xhr.sent[1].finish("b");
  });
  fireEvent.click(screen.getByRole("button", { name: "发送" }));
  await screen.findByText(/b .*重新选择/);
  expect(fetch).toHaveBeenCalledTimes(2);
  expect(fetch.mock.calls[1][0]).toContain("receipt?");
  fireEvent.click(screen.getByRole("button", { name: "移除 b" }));
  expect(screen.getByRole("button", { name: "准备重试" })).toBeEnabled();
});
it("agy_p4_t20 late confirmation cannot leave consumed files in the next draft", async () => {
  const { select, post } = start();
  let finish!: () => void;
  post.mockImplementationOnce(
    async (_, init) =>
      new Promise<Response>((resolve) => {
        const a = JSON.parse(String(init.body));
        finish = () =>
          resolve(
            Response.json({
              hostId: view.hostId,
              sessionId: view.sessionId,
              actionId: a.actionId,
              state: "applied",
            })
          );
      })
  );
  select("a");
  await act(async () => Xhr.sent[0].finish("a"));
  fireEvent.click(screen.getByRole("button", { name: "发送" }));
  fireEvent.change(screen.getByRole("textbox"), { target: { value: "next" } });
  await act(async () => finish());
  expect(screen.getByRole("textbox")).toHaveValue("next");
  expect(screen.queryByRole("button", { name: "移除 a" })).toBeNull();
});
it("agy_p4_t20 blocks inline src aliases while allowing ordinary language", () => {
  render(editor());
  const type = (text: string) =>
    fireEvent.change(screen.getByRole("textbox"), { target: { value: text } });
  type("which file path or image?");
  expect(screen.getByRole("button", { name: "发送" })).toBeEnabled();
  type('<image src="/test/a">');
  expect(screen.getByRole("button", { name: "发送" })).toBeDisabled();
});

it("agy_p4_t20 keeps the original receipt after send is withheld for the occupied lane", async () => {
  const { ui, select, post } = start();
  post.mockRejectedValueOnce(new TypeError("lost"));
  select("a");
  await act(async () => Xhr.sent[0].finish("a"));
  await act(async () => fireEvent.click(screen.getByRole("button", { name: "发送" })));
  ui.rerender(editor({ allowed: ["attach"], binding: "after-submit" }));
  const check = await screen.findByRole("button", { name: "核对送达" });
  expect(screen.queryByRole("button", { name: "发送" })).toBeNull();
  const actionId = JSON.parse(String(post.mock.calls[0][1].body)).actionId;
  post.mockResolvedValueOnce(
    Response.json({ hostId: view.hostId, sessionId: view.sessionId, actionId, state: "applied" })
  );
  await act(async () => fireEvent.click(check));
  expect(post.mock.calls[1][0]).toContain("receipt?");
  expect(screen.queryByRole("button", { name: "移除 a" })).toBeNull();
  expect(screen.getByText("原会话已确认送达")).toBeVisible();
});

it.each(["A", "B"])("agy_p4_t20_f1 chooser across blur to %s", async (viewId) => {
  const { ui } = start();
  const input = screen.getByLabelText("添加附件");
  fireEvent.click(input);
  ui.rerender(editor({ binding: undefined, allowed: [], viewId: undefined, phase: "unknown" }));
  expect(input.isConnected).toBe(true);
  fireEvent.change(input, { target: { files: [new File(["a"], "local")] } });
  expect(Xhr.sent).toHaveLength(0);
  ui.rerender(editor({ viewId, binding: "fresh" }));
  expect(Xhr.sent).toHaveLength(viewId === "A" ? 1 : 0);
  if (viewId === "A") expect(Xhr.sent[0].headers["x-antigravity-expected-binding"]).toBe("fresh");
});
it("agy_p4_t20_f1 checks revoked Attach only by original ID before retry", async () => {
  const { select, post } = start();
  select("one");
  await act(async () => Xhr.sent[0].finish("one"));
  post.mockImplementationOnce(async () => Response.json({ error: "read_only" }, { status: 403 }));
  post.mockImplementationOnce(async (path) =>
    Response.json({
      hostId: view.hostId,
      sessionId: view.sessionId,
      actionId: new URL(path, "https://example.invalid").searchParams.get("action_id"),
      state: "notSent",
    })
  );
  await act(async () => fireEvent.click(screen.getByRole("button", { name: "发送" })));
  expect(post).toHaveBeenCalledTimes(2);
  expect(post.mock.calls[1][0]).toContain("receipt?");
  fireEvent.click(screen.getByRole("button", { name: "移除 one" }));
  fireEvent.change(screen.getByRole("textbox"), { target: { value: "next" } });
  fireEvent.click(screen.getByRole("button", { name: "准备重试" }));
  expect(post).toHaveBeenCalledTimes(2);
});
it("agy_p4_t20_f1 drops chooser selection on revoke", () => {
  const { ui } = start();
  const input = screen.getByLabelText("添加附件");
  fireEvent.click(input);
  ui.rerender(editor({ binding: undefined, allowed: [], viewId: undefined, phase: "unknown" }));
  fireEvent.change(input, { target: { files: [new File(["a"], "local")] } });
  expect(Xhr.sent).toHaveLength(0);
  ui.rerender(editor({ binding: "revoked", allowed: ["send"] }));
  ui.rerender(editor({ binding: "restored", allowed: ["send", "attach"] }));
  expect(Xhr.sent).toHaveLength(0);
});

it("agy_p4_t20 keeps the only upload alive during same-view refresh", async () => {
  const { ui, select, post } = start();
  select("one");
  const abort = vi.spyOn(Xhr.sent[0], "abort");
  ui.rerender(editor({ binding: undefined, allowed: [], viewId: undefined, phase: "unknown" }));
  expect(abort).not.toHaveBeenCalled();
  ui.rerender(editor({ binding: "new" }));
  await act(async () => Xhr.sent[0].finish("one"));
  expect(screen.getByRole("button", { name: "发送" })).toBeEnabled();
  expect(Xhr.sent).toHaveLength(1);
  expect(post).not.toHaveBeenCalled();
});

it("agy_p4_t20 temporarily missing Attach keeps a valid file", async () => {
  const { ui, select, post } = start();
  select("one");
  await act(async () => Xhr.sent[0].finish("one"));
  ui.rerender(editor({ allowed: ["send"] }));
  expect(screen.getByText(/暂时无法发送 1 个附件/)).toBeVisible();
  expect(screen.getByRole("button", { name: "发送" })).toBeDisabled();
  ui.rerender(editor());
  expect(screen.getByRole("button", { name: "发送" })).toBeEnabled();
  expect(Xhr.sent).toHaveLength(1);
  expect(post).not.toHaveBeenCalled();
});

it("agy_p4_t20 never starts a waiting upload after Attach is withdrawn", async () => {
  const { ui, select } = start();
  select("one", "two", "three");
  ui.rerender(editor({ binding: undefined, allowed: [], viewId: undefined, phase: "unknown" }));
  await act(async () => Xhr.sent[0].finish("one"));
  expect(Xhr.sent).toHaveLength(2);
  ui.rerender(editor({ allowed: ["send"] }));
  ui.rerender(editor());
  expect(Xhr.sent).toHaveLength(2);
  expect(screen.getByText(/three.*重新选择/)).toBeVisible();
});

it("agy_p4_t20 drops an upload when a different view has no ticket", () => {
  const { ui, select } = start();
  select("one");
  const abort = vi.spyOn(Xhr.sent[0], "abort");
  ui.rerender(editor({ binding: undefined, allowed: [], viewId: "B", phase: "unknown" }));
  expect(abort).toHaveBeenCalledTimes(1);
  expect(screen.queryByText("one")).toBeNull();
});

it("agy_p4_t27 uploading and ready files stay on queue, never stop, across empty untrusted refresh", async () => {
  const { ui, select, post } = start();
  const busy: Partial<ControlView> = {
    phase: "busy",
    allowed: ["queue", "attach", "stop"],
    turn: "r1",
    outbox: {
      hostId: view.hostId,
      sessionId: view.sessionId,
      viewId: "A",
      revision: "0",
      paused: false,
      waiting: false,
      canResume: false,
      items: [],
    },
  };
  ui.rerender(editor(busy));
  expect(screen.getByRole("button", { name: "停止" })).toBeEnabled();
  select("one");
  expect(screen.queryByRole("button", { name: "停止" })).toBeNull();
  await act(async () => Xhr.sent[0].finish("one"));
  ui.rerender(editor({ binding: undefined, viewId: "B", allowed: [] }));
  ui.rerender(editor({ binding: undefined, viewId: undefined, allowed: [] }));
  expect(screen.queryByText(/one/)).toBeNull();
  ui.rerender(editor(busy));
  expect(screen.queryByRole("button", { name: "停止" })).toBeNull();
  fireEvent.change(screen.getByRole("textbox"), { target: { value: "queue text" } });
  fireEvent.click(screen.getByRole("button", { name: "加入待发" }));
  await waitFor(() => expect(post).toHaveBeenCalledTimes(1));
  expect(JSON.parse(String(post.mock.calls[0][1].body))).toMatchObject({
    kind: "send",
    queueOnly: true,
    text: "queue text",
    objectIds: ["one"],
  });
});

it("agy_r6_t08_02_rebind preserves scoped text but not a former view's upload grant", async () => {
  const { ui, post, select } = start();
  const scope = "a".repeat(64);
  const draw = (id: string) => (
    <Composer
      view={{ ...view, viewId: id, draftScope: scope }}
      reader={{ draftScope: scope, recheck: () => {} }}
      refresh={() => {}}
    />
  );
  ui.rerender(draw("A"));
  const box = screen.getByRole("textbox");
  fireEvent.change(box, { target: { value: "typed" } });
  select("one");
  await act(async () => Xhr.sent[0].finish("fromA"));
  expect(screen.getByRole("button", { name: "发送" })).toBeEnabled();
  ui.rerender(draw("B"));
  expect(box).toHaveValue("typed");
  const send = screen.getByRole("button", { name: "发送" });
  fireEvent.click(send);
  expect(post).not.toHaveBeenCalled();
  expect(send).toBeDisabled();
  expect(screen.getByText(/重新选择/)).toBeVisible();
});
