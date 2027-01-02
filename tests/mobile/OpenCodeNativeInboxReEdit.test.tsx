import userEvent from "@testing-library/user-event";
// 2026-12-08 队列行对齐 Codex（上游 inbox）：位次/预览/字数、steer 不给插队、
// 「重新编辑」的防覆盖 → 撤回 → 有界核对 → 仅在 settled+inbox_cancelled 时回填。
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import OpenCodeNativePanel from "@/mobile/OpenCodeNativePanel";
import {
  addActionAnchor,
  readActionAnchors,
  resetActionAnchorMemoryForTests,
} from "@/mobile/opencodeActionAnchors";
import { submitOpenCodeAction, type ActionView, type InboxView } from "@/mobile/opencodeNativeApi";
import i18n from "@/i18n";
import { rememberConfirmedHostId, currentConfirmedHostId } from "@/mobile/api";
import { advancePairingEpoch, resetPairingEpochForTests } from "@/mobile/pairing-epoch";
import { MockEventSource } from "./eventSourceMock";
import { pinZhNavigator } from "./pinZhNavigator";

let unpin: () => void;
beforeAll(async () => {
  unpin = await pinZhNavigator();
});
afterAll(() => unpin());

const session = "sess-inbox-reedit";
const binding = "bind-inbox";
const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { "cache-control": "no-store" } });

type Routes = {
  inbox?: InboxView[];
  outboxItems?: Record<string, unknown>[];
  viewFields?: Record<string, unknown>;
  preview?: () => Response;
  reselect?: () => Response;
  retract?: ActionView;
  retractStatus?: number;
  retractHang?: boolean;
  verify?: (id: string) => Response | Promise<Response>;
  afterWriteRead?: () => Response | Promise<Response>;
  review?: () => Response | Promise<Response>;
  actionRows?: unknown[];
  deny?: boolean;
  /** GET /opencode/actions/{id}（有界核对） */
  actionRead?: ActionView;
  actionReadStatus?: number;
  readResponse?: (id: string) => Response | Promise<Response>;
  afterRetractInbox?: InboxView[];
  viewRevision?: number;
  capabilityRevision?: string;
  bindingToken?: string;
  promoteCapability?: { allowed: boolean; evidence: string; reasonCode: string | null };
  promoteDecision?: {
    compatibility: "supported" | "unsupported" | "unknown";
    allowed: boolean;
    reasonCode: string | null;
  };
};

let routes: Routes;
let posts: string[];
let postBodies: Array<Record<string, unknown>>;
let postHeaders: Headers[];
let retractStarted: (() => void) | null;
let releaseRetract: ((response: Response | Promise<Response>) => void) | null;

function installServer() {
  vi.stubGlobal("EventSource", MockEventSource as unknown as typeof EventSource);
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.includes("/opencode/route/preview") && routes.preview) return routes.preview();
      if (url.includes("/opencode/route/native") && routes.reselect) return routes.reselect();
      if (url.endsWith("/verify") && routes.verify) return routes.verify(url.split("/").at(-2)!);
      if (url.endsWith("/confirm-unknown"))
        return json({ actionId: url.split("/").at(-2), state: "unknown_confirmed" });
      if (url.endsWith("/abandon-unconfirmed"))
        return json({
          actionId: url.split("/").at(-2),
          state: "unconfirmed",
          reasonCode: "user_abandoned",
        });
      if (
        init?.method === "POST" &&
        new URL(url, "http://localhost").pathname.endsWith("/opencode/actions")
      ) {
        posts.push(url);
        postHeaders.push(new Headers(init.headers));
        const body = JSON.parse(String(init.body ?? "{}")) as Record<string, unknown>;
        postBodies.push(body);
        if (routes.retractHang) {
          retractStarted?.();
          return new Promise<Response>((resolve) => {
            releaseRetract = resolve;
          });
        }
        if (routes.retractStatus === 204) {
          return new Response(null, { status: 204 });
        }
        return json(
          routes.retract
            ? { ...routes.retract, actionId: body.actionId }
            : {
                actionId: String(body.actionId),
                state: "settled",
                reasonCode: "inbox_cancelled",
              }
        );
      }
      if (init?.method && init.method !== "GET") throw new Error(`Unexpected write: ${url}`);
      if (url.includes("/opencode/view") && posts.length && routes.afterWriteRead) {
        const read = routes.afterWriteRead;
        delete routes.afterWriteRead;
        return read();
      }
      if (url.includes("/opencode/view"))
        return json({
          sessionId: session,
          bindingToken: routes.bindingToken ?? binding,
          revision: routes.viewRevision ?? 1,
          complete: true,
          capabilityRevision: routes.capabilityRevision ?? "cap-rev-1",
          capabilities: {
            send: { allowed: true, evidence: "prompt", reasonCode: null },
            retract: { allowed: true, evidence: "delete", reasonCode: null },
            promote_inbox: routes.promoteCapability ?? {
              allowed: false,
              evidence: "patch",
              reasonCode: "OC_GATE_SEMANTICS_UNPROVEN",
            },
          },
          operationDecisions: {
            send: { compatibility: "supported", allowed: true, reasonCode: null },
            retract: { compatibility: "supported", allowed: !routes.deny, reasonCode: null },
            attachments: { compatibility: "supported", allowed: true, reasonCode: null },
            promote_inbox: routes.promoteDecision ?? {
              compatibility: "unknown",
              allowed: false,
              reasonCode: "OC_GATE_SEMANTICS_UNPROVEN",
            },
          },
          readCapabilities: { readActionList: true },
          messages: [],
          pending: [],
          inbox: routes.inbox ?? [],
          runtimeState: "ready",
          files: {},
          route: "opencode_native",
          routeReasonCode: null,
          ...routes.viewFields,
        });
      if (url.includes("/opencode/agents")) return json({ current: "build", options: [] });
      if (url.includes("/opencode/outbox"))
        return json({
          sessionId: session,
          revision: 0,
          paused: false,
          items: routes.outboxItems ?? [],
        });
      if (url.includes("retractItemId=") && routes.review) return routes.review();
      if (url.includes("/opencode/actions?")) return json(routes.actionRows ?? []);
      if (url.includes("/opencode/revoked-archive")) return json({ status: "none" });
      if (url.includes("/opencode/actions/") && routes.readResponse)
        return routes.readResponse(url.split("/").at(-1)!);
      if (url.includes("/opencode/actions/"))
        return json(
          routes.actionRead ?? { actionId: "x", state: "unconfirmed" },
          routes.actionReadStatus
        );
      throw new Error(`Unexpected request: ${url}`);
    })
  );
}

beforeEach(() => {
  resetPairingEpochForTests();
  routes = {};
  posts = [];
  postBodies = [];
  postHeaders = [];
  retractStarted = null;
  releaseRetract = null;
  sessionStorage.clear();
  resetActionAnchorMemoryForTests();
  MockEventSource.reset();
  vi.spyOn(window, "confirm").mockReturnValue(true);
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  sessionStorage.clear();
  resetActionAnchorMemoryForTests();
  MockEventSource.reset();
});

async function renderInbox(item: InboxView, extra: InboxView[] = []) {
  routes.inbox = [item, ...extra];
  installServer();
  render(<OpenCodeNativePanel sessionId={session} />);
  const toggle = await screen.findByTestId("native-inbox-toggle");
  if (toggle.getAttribute("aria-expanded") !== "true") fireEvent.click(toggle);
  await screen.findAllByTestId("native-inbox-item");
}

describe("inbox 行紧凑布局", () => {
  it("位次、首行预览与字数上屏；queue 和 steer 行均不显示插队", async () => {
    await renderInbox(
      {
        attachmentCount: 0,
        objectRevision: "rev-q",
        id: "msg_q",
        text: "排队的第一行\n第二行不显示",
        delivery: "queue",
      },
      [{ id: "msg_s", text: "打断的那条", delivery: "steer" }]
    );
    expect(screen.getByTestId("inbox-position-msg_q").textContent).toBe(
      i18n.t("mobile.openCodeNative.outbox.position", { n: 1 })
    );
    expect(screen.getByTestId("inbox-position-msg_s").textContent).toBe(
      i18n.t("mobile.openCodeNative.outbox.position", { n: 2 })
    );
    expect(screen.getByTestId("inbox-preview-msg_q").textContent).not.toContain("\n");
    expect(screen.getByTestId("inbox-preview-msg_q").textContent).toContain("排队的第一行");
    expect(screen.getByTestId("inbox-length-msg_q").textContent).toBe(
      i18n.t("mobile.openCodeNative.outbox.lengthChars", {
        n: "排队的第一行 第二行不显示".length,
      })
    );
    // 两种投递方式都不显示插队
    expect(screen.queryByTestId("inbox-promote-msg_q")).toBeNull();
    expect(screen.queryByTestId("inbox-promote-msg_s")).toBeNull();
    // 重新编辑只给 queue 行；steer 行不给插队也不给重新编辑（仅状态与撤回）
    expect(screen.getByTestId("inbox-reedit-msg_q")).toBeTruthy();
    expect(screen.queryByTestId("inbox-reedit-msg_s")).toBeNull();
  });

  it("D24 纵深防御：即使漂移/旧后端宣称 promote_inbox supported+allowed，仍隐藏插队且零 POST", async () => {
    routes.promoteCapability = { allowed: true, evidence: "patch", reasonCode: null };
    routes.promoteDecision = { compatibility: "supported", allowed: true, reasonCode: null };
    await renderInbox({ id: "msg_q_drift", text: "漂移后端的排队项", delivery: "queue" }, [
      { id: "msg_s_drift", text: "漂移后端的steer项", delivery: "steer" },
    ]);
    expect(screen.queryByTestId("inbox-promote-msg_q_drift")).toBeNull();
    expect(screen.queryByTestId("inbox-promote-msg_s_drift")).toBeNull();
    expect(
      postBodies.filter(
        (body) => (body.operation as { kind?: string } | undefined)?.kind === "promote_inbox"
      )
    ).toHaveLength(0);
  });
});

describe("inbox 重新编辑", () => {
  it("撤回确定为 settled+inbox_cancelled：透传对象修订并回填原正文到输入框", async () => {
    await renderInbox({
      id: "msg_edit",
      text: "要改的原正文",
      delivery: "queue",
      attachmentCount: 0,
      objectRevision: "obj-rev-inbox-1",
    });
    routes.retract = { actionId: "act", state: "settled", reasonCode: "inbox_cancelled" };
    routes.inbox = []; // 读回：条目已消失
    fireEvent.click(screen.getByTestId("inbox-reedit-msg_edit"));
    await waitFor(() => expect(screen.getByTestId("native-input")).toHaveValue("要改的原正文"));
    expect(posts).toHaveLength(1);
    expect(postBodies[0].operation).toEqual({ kind: "retract", itemId: "msg_edit" });
    expect(postHeaders[0].get("x-opencode-capability-revision")).toBe("cap-rev-1");
    expect(postHeaders[0].get("x-opencode-object-revision")).toBe("obj-rev-inbox-1");
  });

  it("撤回返回 204 空响应：不回填草稿且不重发", async () => {
    await renderInbox({
      id: "msg_204",
      text: "不能回填的正文",
      delivery: "queue",
      attachmentCount: 0,
      objectRevision: "obj-rev-204",
    });
    routes.retractStatus = 204;
    routes.actionRead = { actionId: "act", state: "unconfirmed" };
    routes.inbox = []; // 即使条目从视图消失也不能回填
    fireEvent.click(screen.getByTestId("inbox-reedit-msg_204"));
    const notice = await screen.findByTestId("native-reedit-notice", {}, { timeout: 8000 });
    expect(notice.textContent).toContain(
      i18n.t("mobile.openCodeNative.outbox.reEditRetractFailed")
    );
    expect(screen.getByTestId("native-input")).toHaveValue("");
    expect(posts).toHaveLength(1);
    expect(postHeaders[0].get("x-opencode-object-revision")).toBe("obj-rev-204");
  });

  it("仅条目消失且回执不是 settled+inbox_cancelled（如 confirmed）：不回填草稿", async () => {
    await renderInbox({
      id: "msg_vanish",
      text: "仅消失的正文",
      delivery: "queue",
      attachmentCount: 0,
      objectRevision: "obj-rev-vanish",
    });
    routes.retract = { actionId: "act", state: "confirmed" };
    routes.inbox = []; // 读回：条目已消失，但回执非 inbox_cancelled
    fireEvent.click(screen.getByTestId("inbox-reedit-msg_vanish"));
    const notice = await screen.findByTestId("native-reedit-notice");
    expect(notice.textContent).toContain(
      i18n.t("mobile.openCodeNative.outbox.reEditRetractFailed")
    );
    expect(screen.getByTestId("native-input")).toHaveValue("");
    expect(posts).toHaveLength(1);
    expect(postHeaders[0].get("x-opencode-object-revision")).toBe("obj-rev-vanish");
  });

  it("等待撤回期间用户输入新草稿：不覆盖并发新输入并提示草稿冲突", async () => {
    await renderInbox({
      id: "msg_race",
      text: "原队列正文",
      delivery: "queue",
      attachmentCount: 0,
      objectRevision: "obj-rev-race",
    });
    routes.retractHang = true;
    const started = new Promise<void>((resolve) => {
      retractStarted = resolve;
    });
    fireEvent.click(screen.getByTestId("inbox-reedit-msg_race"));
    await started;
    fireEvent.change(screen.getByTestId("native-input"), { target: { value: "新输入的草稿" } });
    routes.inbox = [];
    await act(async () => {
      releaseRetract?.(
        json({
          actionId: String(postBodies[0].actionId),
          state: "settled",
          reasonCode: "inbox_cancelled",
        })
      );
    });
    const notice = await screen.findByTestId("native-reedit-notice");
    expect(notice.textContent).toContain(
      i18n.t("mobile.openCodeNative.outbox.reEditDraftConflict")
    );
    expect(screen.getByTestId("native-input")).toHaveValue("新输入的草稿");
    expect(posts).toHaveLength(1);
    expect(postHeaders[0].get("x-opencode-object-revision")).toBe("obj-rev-race");
  });

  it("输入框已有草稿且用户取消确认：零撤回、草稿不变", async () => {
    await renderInbox({
      attachmentCount: 0,
      objectRevision: "rev-msg_edit",
      id: "msg_edit",
      text: "原正文",
      delivery: "queue",
    });
    fireEvent.change(screen.getByTestId("native-input"), { target: { value: "已有草稿" } });
    vi.mocked(window.confirm).mockReturnValue(false);
    fireEvent.click(screen.getByTestId("inbox-reedit-msg_edit"));
    await act(async () => {
      await Promise.resolve();
    });
    expect(posts).toHaveLength(0);
    expect(screen.getByTestId("native-input")).toHaveValue("已有草稿");
  });

  it("确认弹窗期间 windowIdentity 变化：中止撤回、零请求且不回填草稿", async () => {
    routes.inbox = [
      {
        attachmentCount: 0,
        objectRevision: "rev-msg_win_switch",
        id: "msg_win_switch",
        text: "窗口A的正文",
        delivery: "queue",
      },
    ];
    installServer();
    const { rerender } = render(<OpenCodeNativePanel sessionId={session} windowIdentity="win-a" />);
    const toggle = await screen.findByTestId("native-inbox-toggle");
    if (toggle.getAttribute("aria-expanded") !== "true") fireEvent.click(toggle);
    await screen.findAllByTestId("native-inbox-item");

    fireEvent.change(screen.getByTestId("native-input"), { target: { value: "窗口A草稿" } });
    vi.mocked(window.confirm).mockImplementation(() => {
      rerender(<OpenCodeNativePanel sessionId={session} windowIdentity="win-b" />);
      return true;
    });
    fireEvent.click(screen.getByTestId("inbox-reedit-msg_win_switch"));
    await act(async () => {
      await Promise.resolve();
    });
    expect(posts).toHaveLength(0);
    expect(screen.getByTestId("native-input")).toHaveValue("");
  });

  it("撤回后读回 delivered_before_retract：不回填，如实提示已被消费", async () => {
    await renderInbox({
      attachmentCount: 0,
      objectRevision: "rev-msg_gone",
      id: "msg_gone",
      text: "已被投递的正文",
      delivery: "queue",
    });
    routes.retract = {
      actionId: "act",
      state: "settled",
      reasonCode: "delivered_before_retract",
    };
    routes.inbox = []; // 读回：不在队（已投递）
    fireEvent.click(screen.getByTestId("inbox-reedit-msg_gone"));
    const notice = await screen.findByTestId("native-reedit-notice");
    expect(notice.textContent).toContain(i18n.t("mobile.openCodeNative.outbox.reEditConsumed"));
    expect(screen.getByTestId("native-input")).toHaveValue("");
  });

  it("撤回仍未确认（有界核对耗尽）：不回填，原项保留并提示失败", async () => {
    await renderInbox({
      attachmentCount: 0,
      objectRevision: "rev-msg_lost",
      id: "msg_lost",
      text: "结果未知的正文",
      delivery: "queue",
    });
    routes.retract = { actionId: "act", state: "unconfirmed" };
    routes.actionRead = { actionId: "act", state: "unconfirmed" };
    // 读回视图仍保留该条（无法证明撤回）
    fireEvent.click(screen.getByTestId("inbox-reedit-msg_lost"));
    const notice = await screen.findByTestId("native-reedit-notice", {}, { timeout: 8000 });
    expect(notice.textContent).toContain(
      i18n.t("mobile.openCodeNative.outbox.reEditRetractFailed")
    );
    expect(screen.getByTestId("native-input")).toHaveValue("");
    expect(screen.getByTestId("native-inbox-item")).toBeTruthy();
    // 只有一次撤回 POST（不重发、不自动重试写）
    expect(posts).toHaveLength(1);
    const writes = vi
      .mocked(fetch)
      .mock.calls.filter(([, init]) => init?.method === "POST")
      .map(([input]) => String(input));
    expect(writes.filter((url) => url.endsWith("/opencode/actions"))).toHaveLength(1);
  });
});

const mixed: InboxView = {
  id: "msg_mixed",
  text: "  原文\n第二行  ",
  delivery: "queue",
  objectRevision: "rev-mixed",
  attachmentCount: 2,
  retractReceiptAvailable: true,
};
const edit = () => screen.getByTestId("inbox-reedit-msg_mixed");
const retract = () => screen.getByTestId("native-inbox-retract");
const draftInput = () => screen.getByTestId("native-input");
const header = "x-opencode-inbox-attachment-confirmation";

describe("原生待发项按原修订确认附件和取稿", () => {
  it.each(["edit", "retract"])("%s 取消明确确认不落锚、不撤回", async (kind) => {
    await renderInbox(mixed);
    vi.mocked(window.confirm).mockReturnValue(false);
    fireEvent.click(kind === "edit" ? edit() : retract());
    expect(window.confirm).toHaveBeenCalledTimes(1);
    expect(vi.mocked(window.confirm).mock.calls[0][0]).toMatch(/OpenCode.*2.*附件/);
    expect(vi.mocked(window.confirm).mock.calls[0][0]).toMatch(/附件.*不会/);
    expect(posts).toEqual([]);
    expect(readActionAnchors(session)).toEqual([]);
    expect(draftInput()).toHaveValue("");
  });
  it("纯附件仍显示数量，单独撤回不自动取稿", async () => {
    await renderInbox({ ...mixed, text: "" });
    expect(screen.getByTestId("native-inbox-item")).toHaveTextContent(/附件 2 个/);
    expect(screen.queryByTestId("inbox-reedit-msg_mixed")).toBeNull();
    fireEvent.change(draftInput(), { target: { value: "保留我" } });
    routes.inbox = [];
    fireEvent.click(retract());
    expect(window.confirm).toHaveBeenCalledTimes(1);
    await waitFor(() => expect(posts).toHaveLength(1));
    expect(postHeaders[0].get(header)).toBe("rev-mixed");
    expect(await screen.findByTestId("native-reedit-notice")).toHaveTextContent("已取消");
    expect(draftInput()).toHaveValue("保留我");
  });
  it("图文先确认附件后另确认替换，取消第二次保留草稿，确认只取完整正文", async () => {
    await renderInbox(mixed);
    fireEvent.change(draftInput(), { target: { value: "旧稿" } });
    vi.mocked(window.confirm).mockReturnValueOnce(true).mockReturnValueOnce(false);
    fireEvent.click(edit());
    expect(window.confirm).toHaveBeenCalledTimes(2);
    expect(posts).toEqual([]);
    expect(draftInput()).toHaveValue("旧稿");
    routes.inbox = [];
    fireEvent.click(edit());
    await waitFor(() => expect(draftInput()).toHaveValue(mixed.text));
    expect(postHeaders[0].get(header)).toBe("rev-mixed");
    expect(postHeaders[0].get("x-opencode-object-revision")).toBe("rev-mixed");
    expect(posts).toHaveLength(1);
    expect(JSON.stringify(postBodies)).not.toContain("原文");
  });
  it.each([undefined, null, -1, 0.5, "0", 2 ** 54])(
    "旧或畸形数量 %s 不能默认为纯文",
    async (count) => {
      await renderInbox({ ...mixed, attachmentCount: count as number });
      expect(screen.queryByTestId("inbox-reedit-msg_mixed")).toBeNull();
      vi.mocked(window.confirm).mockReturnValueOnce(false);
      fireEvent.click(retract());
      expect(window.confirm).toHaveBeenCalledWith(expect.stringMatching(/可能.*附件/));
      expect(posts).toEqual([]);
      routes.inbox = [];
      fireEvent.click(retract());
      await waitFor(() => expect(screen.queryByTestId("native-inbox-item")).toBeNull());
      expect(posts).toHaveLength(1);
      expect(postHeaders[0].has(header)).toBe(false);
    }
  );
  it.each([
    [{ retractBlock: "own_pending" }, /本设备|本机/],
    [{ retractBlock: "other_pending" }, /原设备/],
    [{ retractBlock: "revoked_pending" }, /归档/],
    [{ retractBlock: "unavailable" }, /刷新/],
    [{ objectRevision: "" }, /刷新/],
    [{ objectRevision: undefined }, /刷新/],
  ] as const)("未决或缺修订 %o 仍可读并解释下一步", async (change, reason) => {
    await renderInbox({ ...mixed, ...change });
    expect(screen.getByTestId("native-inbox-item")).toHaveTextContent("原文");
    expect(screen.queryByTestId("native-inbox-retract")).toBeNull();
    expect(screen.queryByTestId("inbox-reedit-msg_mixed")).toBeNull();
    expect(screen.getByTestId("native-inbox-retract-blocked")).toHaveTextContent(reason);
    expect(posts).toEqual([]);
  });
  it("已知不能核实取消时只能独立撤回，缺线索时仍可尝试旧纯文取稿", async () => {
    await renderInbox({ ...mixed, retractReceiptAvailable: false });
    expect(screen.queryByTestId("inbox-reedit-msg_mixed")).toBeNull();
    expect(screen.getByTestId("native-inbox-item")).toHaveTextContent(/无法.*取回/);
    expect(retract()).toBeEnabled();
    cleanup();
    await renderInbox({ ...mixed, attachmentCount: 0, retractReceiptAvailable: undefined });
    routes.inbox = [];
    fireEvent.click(edit());
    await waitFor(() => expect(draftInput()).toHaveValue(mixed.text));
    expect(postHeaders[0].has(header)).toBe(false);
  });
  it("不可借有正文的 steering 状态重新编辑", async () => {
    await renderInbox({ ...mixed, state: "steering" });
    expect(screen.queryByTestId("inbox-reedit-msg_mixed")).toBeNull();
    expect(retract()).toBeEnabled();
  });
  it("确认期间新输入不被覆盖，放弃本次撤回", async () => {
    await renderInbox(mixed);
    vi.mocked(window.confirm).mockImplementationOnce(() => {
      fireEvent.change(draftInput(), { target: { value: "新输入" } });
      return true;
    });
    fireEvent.click(edit());
    await act(async () => {});
    expect(posts).toEqual([]);
    expect(draftInput()).toHaveValue("新输入");
  });
  it("已有同窗原动作从服务端恢复时，该项锁和恢复入口一起可见", async () => {
    routes.actionRows = [
      { operation: "retract", actionId: "old", nativeId: mixed.id, state: "unconfirmed" },
    ];
    await renderInbox(mixed);
    expect(await screen.findByTestId("native-action-verify")).toBeEnabled();
    expect(screen.queryByTestId("native-inbox-retract")).toBeNull();
    expect(screen.getByTestId("native-inbox-retract-blocked")).toHaveTextContent("核对");
    expect(posts).toEqual([]);
  });
  it("旁窗同项不挡点击，有界核对得到取消立即清原锚且不清旁窗", async () => {
    addActionAnchor(session, {
      actionId: "elsewhere",
      kind: "retract",
      targetId: mixed.id,
      windowIdentity: "a",
    });
    routes.inbox = [mixed];
    routes.retract = { actionId: "mock", state: "unconfirmed" };
    routes.verify = (actionId) =>
      json({ actionId, state: "settled", reasonCode: "inbox_cancelled" });
    installServer();
    render(<OpenCodeNativePanel sessionId={session} windowIdentity="b" />);
    const button = await screen.findByTestId("inbox-reedit-msg_mixed");
    routes.inbox = [];
    fireEvent.click(button);
    await waitFor(() => expect(posts).toHaveLength(1));
    await waitFor(() => expect(draftInput()).toHaveValue(mixed.text));
    expect(readActionAnchors(session).map((a) => a.actionId)).toEqual(["elsewhere"]);
    expect(posts[0]).toContain("windowIdentity=b");
    expect(posts).toHaveLength(1);
  });
  it("有界核对得到原 ID 已消费时清锚不取稿，不能仅等自动核对", async () => {
    await renderInbox(mixed);
    routes.inbox = [];
    routes.retract = { actionId: "mock", state: "acknowledged" };
    routes.verify = (actionId) =>
      json({ actionId, state: "settled", reasonCode: "delivered_before_retract" });
    fireEvent.click(edit());
    expect(await screen.findByTestId("native-reedit-notice")).toHaveTextContent("已被投递");
    expect(readActionAnchors(session)).toEqual([]);
    expect(draftInput()).toHaveValue("");
    expect(posts).toHaveLength(1);
  });
});

it("F5 后按在场原锚核实取消，原取稿承诺失效，用户可明确撤回下一项", async () => {
  await renderInbox(mixed);
  routes.retract = { actionId: "mock", state: "unconfirmed" };
  fireEvent.click(edit());
  await screen.findByTestId("native-reedit-notice");
  const first = String(postBodies[0].actionId);
  expect(readActionAnchors(session).map((a) => a.actionId)).toEqual([first]);
  expect(JSON.stringify(sessionStorage)).not.toContain("第二行");
  cleanup();
  resetActionAnchorMemoryForTests();
  routes.inbox = [{ ...mixed, retractBlock: "own_pending" }];
  routes.verify = (actionId) => json({ actionId, state: "settled", reasonCode: "inbox_cancelled" });
  render(<OpenCodeNativePanel sessionId={session} />);
  await screen.findByTestId("native-inbox-retract-blocked");
  fireEvent.change(draftInput(), { target: { value: "新稿" } });
  routes.inbox = [{ ...mixed, objectRevision: "rev-next", text: "下一项" }];
  routes.viewRevision = 2;
  fireEvent.click(screen.getByTestId("native-action-verify"));
  await waitFor(() => expect(readActionAnchors(session)).toEqual([]));
  expect(await screen.findByText(/该项已取消/)).toBeVisible();
  expect(draftInput()).toHaveValue("新稿");
  expect(posts).toHaveLength(1);
  await screen.findByText("下一项");
  routes.inbox = [];
  routes.retract = { actionId: "mock", state: "settled", reasonCode: "inbox_cancelled" };
  fireEvent.click(retract());
  await waitFor(() => expect(posts).toHaveLength(2));
  expect(postBodies[1].actionId).not.toBe(first);
  expect(postHeaders[1].get(header)).toBe("rev-next");
  await waitFor(() => expect(screen.queryByTestId("native-inbox-item")).toBeNull());
  expect(draftInput()).toHaveValue("新稿");
});

it("明示放弃在飞待核对意图后，迟到的取消回执不再回填", async () => {
  routes.retractHang = true;
  await renderInbox(mixed);
  fireEvent.click(edit());
  await waitFor(() => expect(posts).toHaveLength(1));
  fireEvent.click(await screen.findByTestId("native-action-abandon"));
  await waitFor(() => expect(readActionAnchors(session)).toEqual([]));
  routes.inbox = [];
  await act(async () =>
    releaseRetract?.(
      json({
        actionId: postBodies[0].actionId,
        state: "settled",
        reasonCode: "inbox_cancelled",
      })
    )
  );
  expect(posts).toHaveLength(1);
  expect(draftInput()).toHaveValue("");
});

it("撤回等待中同 ID 原行被替换，迟到取消不把旧正文填回新项", async () => {
  routes.retractHang = true;
  await renderInbox(mixed);
  fireEvent.click(edit());
  await waitFor(() => expect(posts).toHaveLength(1));
  routes.inbox = [{ ...mixed, text: "替换后的条目", objectRevision: "rev-next" }];
  routes.viewRevision = 2;
  act(() => MockEventSource.latest().emit("revision", "2"));
  await screen.findByText("替换后的条目");
  routes.inbox = [];
  await act(async () =>
    releaseRetract?.(
      json({
        actionId: postBodies[0].actionId,
        state: "settled",
        reasonCode: "inbox_cancelled",
      })
    )
  );
  expect(draftInput()).toHaveValue("");
  expect(posts).toHaveLength(1);
});

it("权限未放行不发撤回，不影响原动作核对", async () => {
  routes.deny = true;
  routes.actionRows = [{ actionId: "other", operation: "retract", state: "unconfirmed" }];
  await renderInbox(mixed);
  expect(await screen.findByTestId("native-action-verify")).toBeEnabled();
  expect(screen.queryByTestId("native-inbox-retract")).toBeNull();
  expect(screen.queryByTestId("inbox-reedit-msg_mixed")).toBeNull();
  expect(posts).toEqual([]);
});

it("英文提示明确待发项和附件不会恢复，取消不发出任何动作", async () => {
  await i18n.changeLanguage("en");
  try {
    await renderInbox(mixed);
    vi.mocked(window.confirm).mockReturnValue(false);
    fireEvent.click(edit());
    expect(window.confirm).toHaveBeenCalledWith(
      expect.stringMatching(/pending.*2.*attachment.*OpenCode.*text.*will not be restored/i)
    );
    expect(posts).toEqual([]);
  } finally {
    await i18n.changeLanguage("zh");
  }
});

it("错修订和非撤回操作都不能夹带原生附件确认", async () => {
  installServer();
  for (const operation of [
    { kind: "retract", itemId: "m" },
    { kind: "promote_inbox", itemId: "m" },
    { kind: "stop_session" },
    { kind: "retract_outbox", targetActionId: "local" },
  ] as const) {
    await submitOpenCodeAction(
      { actionId: operation.kind, sessionId: session, bindingToken: binding, operation },
      undefined,
      undefined,
      undefined,
      "cap",
      "rev",
      undefined,
      undefined,
      operation.kind === "retract" ? "wrong" : "rev"
    );
  }
  expect(postHeaders).toHaveLength(4);
  expect(postHeaders.every((h) => !h.has(header))).toBe(true);
});

const panel = (windowDetached = false) => (
  <OpenCodeNativePanel
    sessionId={session}
    windowIdentity="window-A"
    windowDetached={windowDetached}
  />
);
async function mountedWindow() {
  routes.inbox = [mixed];
  installServer();
  const mounted = render(panel());
  await screen.findByTestId("inbox-reedit-msg_mixed");
  return mounted;
}

it("失联和复联旧快照都只读，原窗新读到达才可撤回", async () => {
  const mounted = await mountedWindow();
  fireEvent.change(draftInput(), { target: { value: "现有草稿" } });
  mounted.rerender(panel(true));
  expect(screen.queryByTestId("native-inbox-retract")).toBeNull();
  expect(screen.queryByTestId("inbox-reedit-msg_mixed")).toBeNull();
  expect(screen.getByTestId("native-inbox-retract-blocked")).toHaveTextContent(/失联|重新/);
  mounted.rerender(panel());
  expect(screen.queryByTestId("native-inbox-retract")).toBeNull();
  expect(screen.getByTestId("native-inbox-retract-blocked")).toHaveTextContent(/刷新|重新读取/);
  expect(draftInput()).toHaveValue("现有草稿");
  routes.viewRevision = 2;
  act(() => MockEventSource.latest().emit("revision", "2"));
  expect(await screen.findByTestId("native-inbox-retract")).toBeEnabled();
  expect(posts).toEqual([]);
});

it.each(["失联", "换配对"])("确认时%s，不能补交旧点击", async (kind) => {
  const mounted = await mountedWindow();
  vi.mocked(window.confirm).mockImplementationOnce(() => {
    if (kind === "失联") mounted.rerender(panel(true));
    else advancePairingEpoch();
    return true;
  });
  await act(async () => fireEvent.click(edit()));
  expect(posts).toEqual([]);
  expect(readActionAnchors(session)).toEqual([]);
});

it.each(["失联再恢复", "换配对"])("在途%s，原动作取消回执不可填入新页面", async (kind) => {
  routes.retractHang = true;
  const mounted = await mountedWindow();
  fireEvent.change(draftInput(), { target: { value: "当前输入" } });
  fireEvent.click(edit());
  await waitFor(() => expect(posts).toHaveLength(1));
  if (kind === "失联再恢复") {
    mounted.rerender(panel(true));
    expect(screen.getByTestId("native-action-verify")).toBeEnabled();
    mounted.rerender(panel());
  } else
    act(() => {
      advancePairingEpoch();
    });
  routes.inbox = [];
  await act(async () =>
    releaseRetract?.(
      json({ actionId: postBodies[0].actionId, state: "settled", reasonCode: "inbox_cancelled" })
    )
  );
  expect(draftInput()).toHaveValue("当前输入");
  expect(posts).toHaveLength(1);
});

it.each([
  [409, "OC_BINDING_STALE"],
  [409, "OC_RUNTIME_UNVERIFIED"],
  [403, "OC_FORBIDDEN"],
  [401, "OC_UNAUTHORIZED"],
  [503, "OC_RUNTIME_UNVERIFIED"],
] as const)("原动作取消但原窗复读被明确拒绝 %i %s 时不泄露旧正文", async (status, error) => {
  await mountedWindow();
  routes.inbox = [];
  routes.afterWriteRead = () => json({ error }, status);
  await act(async () => fireEvent.click(edit()));
  expect(posts).toHaveLength(1);
  expect(draftInput()).toHaveValue("");
  expect(readActionAnchors(session)).toEqual([]);
});
it("原操作正式取消，原窗复读网络超时仍可取回原稿", async () => {
  await mountedWindow();
  routes.inbox = [];
  routes.afterWriteRead = () => {
    throw new DOMException("timeout", "TimeoutError");
  };
  fireEvent.click(edit());
  await waitFor(() => expect(draftInput()).toHaveValue(mixed.text));
  expect(posts).toHaveLength(1);
});

it.each(["verify", "abandon"])(
  "F5 无窗页仅展示真正阻挡撤回的一条已知来源锚，手动 %s 解除",
  async (mode) => {
    for (const [id, item] of [
      ["old", mixed.id],
      ["unrelated", "another"],
    ]) {
      addActionAnchor(session, {
        actionId: id,
        kind: "retract",
        targetId: item,
        windowIdentity: "window-A",
      });
    }
    resetActionAnchorMemoryForTests();
    routes.inbox = [mixed];
    routes.verify = (actionId) =>
      json({ actionId, state: "settled", reasonCode: "delivered_before_retract" });
    installServer();
    render(<OpenCodeNativePanel sessionId={session} autoVerifyDelayMs={0} />);
    await screen.findByTestId("native-inbox-retract-blocked");
    const row = screen.getByTestId("native-action-anchor");
    expect(row).toHaveAttribute("data-action-id", "old");
    expect(row).toHaveTextContent(/原窗口|原窗|其他窗口/);
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
    expect(vi.mocked(fetch).mock.calls.some(([u]) => String(u).endsWith("/old/verify"))).toBe(
      false
    );
    fireEvent.click(screen.getByTestId("native-action-" + mode));
    await screen.findByTestId("native-inbox-retract");
    expect(readActionAnchors(session).map((a) => a.actionId)).toEqual(["unrelated"]);
    expect(posts).toEqual([]);
    routes.inbox = [];
    fireEvent.click(retract());
    await waitFor(() => expect(posts).toHaveLength(1));
    expect(postBodies[0].actionId).not.toBe("old");
    expect(posts[0]).not.toContain("windowIdentity");
    await waitFor(() => expect(screen.queryByTestId("native-inbox-item")).toBeNull());
  }
);

it.each(["manual", "auto"])("同页 %s 核对正式结果后不再保留已清锚动作的未知提示", async (mode) => {
  routes.inbox = [mixed];
  routes.retract = { actionId: "mock", state: "unconfirmed" };
  routes.verify = (actionId) =>
    json({
      actionId,
      state: "settled",
      reasonCode: mode === "manual" ? "inbox_cancelled" : "delivered_before_retract",
    });
  installServer();
  render(
    <OpenCodeNativePanel sessionId={session} autoVerifyDelayMs={mode === "auto" ? 100 : 15000} />
  );
  await screen.findByTestId("native-inbox-retract");
  fireEvent.click(retract());
  expect(await screen.findByTestId("native-reedit-notice")).toHaveTextContent("未确认");
  routes.inbox = [];
  if (mode === "manual") fireEvent.click(screen.getByTestId("native-action-verify"));
  expect(await screen.findByTestId("native-action-verify-success")).toHaveTextContent(
    mode === "manual" ? "已取消" : "已被投递"
  );
  fireEvent.click(screen.getByTestId("native-action-verify-success-dismiss"));
  expect(screen.queryByText(/撤回结果未确认/)).toBeNull();
  expect(readActionAnchors(session)).toEqual([]);
  expect(draftInput()).toHaveValue("");
  expect(posts).toHaveLength(1);
});

it("回读已出现同号新修订，只显示旧项正式取消，不给新项贴旧标签", async () => {
  await renderInbox(mixed);
  routes.inbox = [{ ...mixed, text: "新项", objectRevision: "replacement" }];
  routes.viewRevision = 2;
  fireEvent.click(edit());
  await screen.findByText("新项");
  expect(screen.queryByTestId("native-inbox-note")).toBeNull();
  expect(screen.getByTestId("native-reedit-notice")).toHaveTextContent("已取消");
  expect(edit()).toBeEnabled();
  expect(draftInput()).toHaveValue("");
  expect(posts).toHaveLength(1);
});

it("同一修订的正式回执与原队列在场矛盾，不能取稿或声称取消", async () => {
  await renderInbox(mixed);
  fireEvent.click(edit());
  expect(await screen.findByTestId("native-inbox-note")).toHaveTextContent(/仍在/);
  expect(screen.queryByText(/该项已取消/)).toBeNull();
  expect(draftInput()).toHaveValue("");
});

it("旧核对迟到不清除另一条较新撤回的未知提示", async () => {
  const other = { ...mixed, id: "msg_other", text: "第二项", objectRevision: "other" };
  await renderInbox(mixed, [other]);
  routes.retract = { actionId: "mock", state: "unconfirmed" };
  fireEvent.click(screen.getAllByTestId("native-inbox-retract")[0]);
  await screen.findByTestId("native-reedit-notice");
  let resolve!: (r: Response) => void;
  routes.verify = () =>
    new Promise((done) => {
      resolve = done;
    });
  fireEvent.click(screen.getByTestId("native-action-verify"));
  fireEvent.click(retract());
  await waitFor(() => expect(posts).toHaveLength(2));
  await screen.findByTestId("native-reedit-notice");
  await act(async () =>
    resolve(
      json({
        actionId: postBodies[0].actionId,
        state: "settled",
        reasonCode: "delivered_before_retract",
      })
    )
  );
  expect(screen.getByTestId("native-reedit-notice")).toHaveTextContent("未确认");
  expect(readActionAnchors(session).map((a) => a.actionId)).toEqual([postBodies[1].actionId]);
});

it("同页核对先完成，迟到的写后 GET 不复活原动作的未知提示", async () => {
  await renderInbox(mixed);
  let release!: (response: Response) => void;
  routes.afterWriteRead = () =>
    new Promise((done) => {
      release = done;
    });
  routes.retract = { actionId: "mock", state: "unconfirmed" };
  routes.verify = (actionId) =>
    json({ actionId, state: "settled", reasonCode: "delivered_before_retract" });
  await act(async () => fireEvent.click(retract()));
  expect(release).toBeTypeOf("function");
  routes.inbox = [];
  fireEvent.click(screen.getByTestId("native-action-verify"));
  await screen.findByTestId("native-action-verify-success");
  await act(async () => release(json({ sessionId: session, bindingToken: binding, inbox: [] })));
  expect(screen.queryByText(/撤回结果未确认/)).toBeNull();
  expect(readActionAnchors(session)).toEqual([]);
  expect(posts).toHaveLength(1);
});

it.each([{ bindingRequired: true }, { routeVersion: 2 }, { route: "legacy" }])(
  "写后 GET 即使 200，明确身份失效也不补旧正文 %j",
  async (change) => {
    await mountedWindow();
    routes.inbox = [];
    routes.afterWriteRead = () =>
      json({
        sessionId: session,
        bindingToken: binding,
        route: "opencode_native",
        inbox: [],
        ...change,
      });
    await act(async () => fireEvent.click(edit()));
    expect(posts).toHaveLength(1);
    expect(draftInput()).toHaveValue("");
    expect(readActionAnchors(session)).toEqual([]);
  }
);

const transportTimeout = () =>
  json(
    {
      error: "OC_TRANSPORT_TIMEOUT",
      reasonCode: "OC_TRANSPORT_TIMEOUT",
      reason: "native transport timed out",
    },
    409
  );

it.each([502, 503])("稳定版本读回 HTTP %i 截断，不能借用正式取消取稿", async (status) => {
  await mountedWindow();
  routes.afterWriteRead = () => new Response("{", { status });
  routes.inbox = [];
  await act(async () => fireEvent.click(edit()));
  expect(draftInput()).toHaveValue("");
  expect(posts).toHaveLength(1);
  expect(readActionAnchors(session)).toEqual([]);
});

it("真实上游超时 409 不否决同一动作的正式取消", async () => {
  await mountedWindow();
  routes.afterWriteRead = transportTimeout;
  routes.inbox = [];
  await act(async () => fireEvent.click(edit()));
  expect(draftInput()).toHaveValue(mixed.text);
  expect(readActionAnchors(session)).toEqual([]);
  expect(posts).toHaveLength(1);
});

it("单凭上游超时 409 不能认定取消，保留原动作", async () => {
  await mountedWindow();
  routes.afterWriteRead = transportTimeout;
  routes.retract = { actionId: "mock", state: "unconfirmed" };
  await act(async () => fireEvent.click(retract()));
  expect(screen.getByTestId("native-reedit-notice")).toHaveTextContent("未确认");
  expect(draftInput()).toHaveValue("");
  expect(readActionAnchors(session).map((a) => a.actionId)).toEqual([postBodies[0].actionId]);
  expect(posts).toHaveLength(1);
});

it.each([
  [409, { error: "OC_ACTION_CONFLICT", reasonCode: "OC_ACTION_CONFLICT" }],
  [409, { error: "OC_TRANSPORT_TIMEOUT", reasonCode: "OC_BINDING_STALE" }],
  [403, { error: "OC_TRANSPORT_TIMEOUT", reasonCode: "OC_TRANSPORT_TIMEOUT" }],
  [409, {}],
] as const)("冲突及不可信超时形态 %i %o 不能开启取稿", async (status, body) => {
  await mountedWindow();
  routes.afterWriteRead = () => json(body, status);
  routes.inbox = [];
  await act(async () => fireEvent.click(edit()));
  expect(draftInput()).toHaveValue("");
  const notice = screen.getByTestId("native-reedit-notice");
  expect(notice).toHaveTextContent(/已取消.*未取回/);
  expect(notice).not.toHaveTextContent(/核对原操作/);
  expect(readActionAnchors(session)).toEqual([]);
});

it.each(["binding", "authorization"])(
  "未决撤回遇 %s 拒读，恢复后正式核对只清这次拒读提示",
  async (reason) => {
    await mountedWindow();
    routes.retract = { actionId: "mock", state: "unconfirmed" };
    routes.afterWriteRead = () =>
      reason === "binding"
        ? json({ sessionId: session, bindingToken: "another", inbox: [] })
        : json({ error: "OC_UNAUTHORIZED" }, 403);
    await act(async () => fireEvent.click(edit()));
    expect(screen.getByTestId("native-reedit-notice")).toHaveTextContent("核对原操作");
    fireEvent.change(draftInput(), { target: { value: "原稿保留" } });
    routes.verify = (actionId) =>
      json({
        actionId,
        state: "settled",
        reasonCode: reason === "binding" ? "inbox_cancelled" : "delivered_before_retract",
      });
    routes.inbox = [{ ...mixed, text: "新项", objectRevision: "rev-next" }];
    routes.viewRevision = 2;
    fireEvent.click(screen.getByTestId("native-action-verify"));
    await screen.findByText("新项");
    expect(screen.getByTestId("native-action-verify-success")).toHaveTextContent(
      reason === "binding" ? "已取消" : "已被投递"
    );
    expect(screen.queryByTestId("native-reedit-notice")).toBeNull();
    expect(readActionAnchors(session)).toEqual([]);
    expect(draftInput()).toHaveValue("原稿保留");
    expect(posts).toHaveLength(1);
  }
);

it("已消费后写后读被拒，提示实际结果且无失效核对出口", async () => {
  await mountedWindow();
  routes.retract = { actionId: "mock", state: "settled", reasonCode: "delivered_before_retract" };
  routes.afterWriteRead = () => json({ error: "OC_UNAUTHORIZED" }, 403);
  await act(async () => fireEvent.click(edit()));
  expect(screen.getByTestId("native-reedit-notice")).toHaveTextContent("已被投递");
  expect(screen.getByTestId("native-reedit-notice")).not.toHaveTextContent("核对原操作");
  expect(draftInput()).toHaveValue("");
  expect(readActionAnchors(session)).toEqual([]);
});

async function originalWindowRecovery() {
  addActionAnchor(session, {
    actionId: "original",
    kind: "retract",
    targetId: mixed.id,
    windowIdentity: "source",
  });
  resetActionAnchorMemoryForTests();
  routes.inbox = [mixed];
  installServer();
  const mounted = render(<OpenCodeNativePanel sessionId={session} />);
  await screen.findByTestId("native-action-verify");
  return mounted;
}
const checkOriginal = async () => {
  await act(async () => fireEvent.click(screen.getByTestId("native-action-verify")));
};
const originalRecoveryRow = () =>
  screen.getAllByTestId("native-action-anchor").find((row) => row.dataset.actionId === "original")!;

it("旧无窗页手动核对已派发，清单刷新、404、503 均不能复活放弃，随后未知可放弃", async () => {
  routes.viewFields = { readCapabilities: { readActionList: true, confirmUnknown: true } };
  await originalWindowRecovery();
  routes.verify = (actionId) => json({ actionId, state: "dispatching", runtimeDead: true });
  await checkOriginal();
  expect(originalRecoveryRow()).toHaveTextContent(/派发/);
  expect(screen.queryByTestId("native-action-abandon")).toBeNull();
  expect(screen.queryByTestId("native-action-confirm-unknown")).toBeNull();
  routes.viewRevision = 2;
  routes.inbox = [{ ...mixed, text: "刷新同项" }];
  act(() => MockEventSource.latest().emit("revision", "2"));
  await screen.findByText("刷新同项");
  await act(async () => {
    addActionAnchor(session, {
      actionId: "unrelated",
      kind: "retract",
      targetId: "unrelated",
      windowIdentity: "another",
    });
  });
  for (const status of [404, 503]) {
    routes.verify = () =>
      json({ error: status === 404 ? "OC_ACTION_NOT_FOUND" : "OC_READ_BUSY" }, status);
    await checkOriginal();
    expect(screen.queryByTestId("native-action-abandon")).toBeNull();
    expect(screen.getByTestId("native-action-verify")).toBeEnabled();
  }
  routes.verify = (actionId) => json({ actionId, state: "unconfirmed", runtimeDead: true });
  await checkOriginal();
  expect(screen.getByTestId("native-action-confirm-unknown")).toBeVisible();
  fireEvent.click(await screen.findByTestId("native-action-abandon"));
  await screen.findByTestId("native-inbox-retract");
  expect(readActionAnchors(session).map((a) => a.actionId)).toEqual(["unrelated"]);
  expect(posts).toEqual([]);
});

it.each(["pairing", "detach"])(
  "原窗手动核对在 %s 前发起，迟到结案不能对现页解锁",
  async (change) => {
    const mounted = await originalWindowRecovery();
    let release!: (r: Response) => void;
    routes.verify = () =>
      new Promise((done) => {
        release = done;
      });
    fireEvent.click(screen.getByTestId("native-action-verify"));
    if (change === "pairing")
      act(() => {
        advancePairingEpoch();
      });
    else {
      mounted.rerender(<OpenCodeNativePanel sessionId={session} windowDetached />);
      mounted.rerender(<OpenCodeNativePanel sessionId={session} />);
    }
    await act(async () =>
      release(json({ actionId: "original", state: "settled", reasonCode: "inbox_cancelled" }))
    );
    expect(readActionAnchors(session).map((a) => a.actionId)).toEqual(["original"]);
    expect(screen.queryByTestId("native-action-verify-success")).toBeNull();
    expect(screen.getByTestId("native-action-verify")).toBeEnabled();
    expect(posts).toEqual([]);
  }
);

describe("逐窗首个撤回与首次路由版本", () => {
  const firstItem = { ...mixed, attachmentCount: 1 };
  const firstHost = "first-window-host";
  const physical = {
    routeVersion: null,
    bindingRequired: false,
    attributionTrack: "physical_v2",
    serviceId: "first-service",
    servicePid: 9102,
    serviceUrl: "http://fixture.invalid",
    directory: "/fixture/first",
    admissionEvidence: { ownership: "verified", version: 1 },
    readCapabilities: { readActionList: true, reselect: true },
  };
  let priorHost: string;
  beforeEach(() => {
    priorHost = currentConfirmedHostId();
    rememberConfirmedHostId(firstHost);
    routes.viewFields = { ...physical };
    routes.inbox = [firstItem];
    routes.capabilityRevision = "cap-before";
  });
  afterEach(() => rememberConfirmedHostId(priorHost));
  const physicalPanel = (
    windowIdentity = "first-window",
    expectedHostId = firstHost,
    windowDetached = false
  ) => (
    <OpenCodeNativePanel
      sessionId={session}
      windowIdentity={windowIdentity || undefined}
      expectedHostId={expectedHostId}
      windowDetached={windowDetached}
    />
  );
  async function firstPage(windowIdentity = "first-window") {
    installServer();
    const result = render(physicalPanel(windowIdentity));
    await screen.findByTestId("inbox-reedit-msg_mixed");
    return result;
  }
  function claimed(changes: Record<string, unknown> = {}, inbox: InboxView[] = []) {
    routes.viewFields = { ...physical, routeVersion: 1, ...changes };
    routes.capabilityRevision = "cap-after";
    routes.viewRevision = 2;
    routes.inbox = inbox;
  }
  async function hangFirst() {
    routes.retractHang = true;
    fireEvent.click(edit());
    await waitFor(() => expect(posts).toHaveLength(1));
  }
  async function finishFirst(state = "settled", reasonCode = "inbox_cancelled") {
    await act(async () =>
      releaseRetract?.(json({ actionId: postBodies[0].actionId, state, reasonCode }))
    );
  }
  it("首次点击取消后再确认，只发一次，写后 GET 从明确 null 到 1，恢复原正文", async () => {
    await firstPage();
    vi.mocked(window.confirm).mockReturnValueOnce(false);
    fireEvent.click(edit());
    expect(posts).toEqual([]);
    claimed();
    await act(async () => fireEvent.click(edit()));
    expect(postHeaders[0].get(header)).toBe("rev-mixed");
    expect(postHeaders[0].get("x-opencode-capability-revision")).toBe("cap-before");
    expect(posts).toHaveLength(1);
    expect(draftInput()).toHaveValue(mixed.text);
    expect(screen.queryByTestId("native-attachment")).toBeNull();
    expect(readActionAnchors(session)).toEqual([]);
  });

  it.each(["posted", "verify"])("SSE 先到版本 1，%s 后到正式取消才取回文字", async (source) => {
    await firstPage();
    await hangFirst();
    claimed();
    act(() => MockEventSource.latest().emit("revision", "2"));
    await waitFor(() => expect(screen.queryByTestId("native-inbox-item")).toBeNull());
    expect(draftInput()).toHaveValue("");
    if (source === "verify") {
      routes.verify = (actionId) =>
        json({ actionId, state: "settled", reasonCode: "inbox_cancelled" });
      await finishFirst("unconfirmed", "readback_failed");
    } else await finishFirst();
    await waitFor(() => expect(draftInput()).toHaveValue(mixed.text));
    expect(readActionAnchors(session)).toEqual([]);
    expect(posts).toHaveLength(1);
  });

  describe.each(["post", "verify"])("通用核对先确认取消，原 %s 迟回", (source) => {
    it.each([
      "403",
      "wrongId",
      "invalidJson",
      "502",
      "invalidState",
      "stale",
      "revoked",
      "network",
      "timeout",
      "upstream",
    ])("%s 必须区分冲突和传输失败", async (kind) => {
      await firstPage();
      let release!: (response: Response | Promise<Response>) => void;
      if (source === "post") {
        await hangFirst();
        release = releaseRetract!;
      } else {
        claimed();
        routes.retract = { actionId: "fixture", state: "unconfirmed" };
        routes.verify = () =>
          new Promise((done) => {
            release = done;
          });
        fireEvent.click(edit());
        await waitFor(() => expect(release).toBeTypeOf("function"));
      }
      claimed();
      act(() => MockEventSource.latest().emit("revision", "2"));
      await waitFor(() => expect(screen.queryByTestId("native-inbox-item")).toBeNull());
      routes.verify = (actionId) =>
        json({ actionId, state: "settled", reasonCode: "inbox_cancelled" });
      fireEvent.click(screen.getByTestId("native-action-verify"));
      await screen.findByTestId("native-action-verify-success");
      await act(async () => {
        switch (kind) {
          case "403":
            return release(json({ error: "OC_UNAUTHORIZED" }, 403));
          case "wrongId":
            return release(
              json({ actionId: "other", state: "settled", reasonCode: "inbox_cancelled" })
            );
          case "invalidJson":
            return release(new Response("{"));
          case "502":
            return release(new Response("{", { status: 502 }));
          case "invalidState":
            return release(json({ actionId: postBodies[0].actionId, state: "broken" }));
          case "stale":
            return release(
              json({
                actionId: postBodies[0].actionId,
                state: "unconfirmed",
                reasonCode: "OC_BINDING_STALE",
              })
            );
          case "revoked":
            return release(
              json({
                actionId: postBodies[0].actionId,
                state: "unconfirmed",
                reasonCode: "OC_UNAUTHORIZED",
              })
            );
          case "network":
            return release(Promise.reject(new TypeError("offline")));
          case "timeout":
            return release(Promise.reject(new DOMException("timeout", "AbortError")));
          case "upstream":
            return release(transportTimeout());
        }
      });
      expect(draftInput()).toHaveValue(
        ["network", "timeout", "upstream"].includes(kind) ? mixed.text : ""
      );
      expect(posts).toHaveLength(1);
      expect(readActionAnchors(session)).toEqual([]);
    });
  });

  it.each(["post", "verify", "consumed", "draft", "changed", "wrongTarget"])(
    "通用核对先确认取消，仍在途的 %s 取稿须核对迟到冲突",
    async (source) => {
      await firstPage();
      let release!: (r: Response) => void;
      if (source !== "verify") await hangFirst();
      else {
        claimed();
        routes.retract = { actionId: "fixture", state: "unconfirmed" };
        routes.verify = () =>
          new Promise((done) => {
            release = done;
          });
        fireEvent.click(edit());
        await waitFor(() => expect(release).toBeTypeOf("function"));
      }
      claimed();
      act(() => MockEventSource.latest().emit("revision", "2"));
      await waitFor(() => expect(screen.queryByTestId("native-inbox-item")).toBeNull());
      routes.verify = (actionId) =>
        json({ actionId, state: "settled", reasonCode: "inbox_cancelled" });
      fireEvent.click(screen.getByTestId("native-action-verify"));
      await screen.findByTestId("native-action-verify-success");
      expect(readActionAnchors(session)).toEqual([]);
      if (source === "draft") fireEvent.change(draftInput(), { target: { value: "新草稿" } });
      if (source === "changed") claimed({}, [{ ...firstItem, objectRevision: "new-row" }]);
      if (source === "consumed") await finishFirst("settled", "delivered_before_retract");
      else if (source === "wrongTarget")
        await act(async () =>
          releaseRetract?.(
            json({
              actionId: postBodies[0].actionId,
              state: "settled",
              reasonCode: "inbox_cancelled",
              nativeId: "other",
            })
          )
        );
      else if (source !== "verify") await finishFirst("unconfirmed", "readback_failed");
      else
        await act(async () =>
          release(json({ actionId: postBodies[0].actionId, state: "unconfirmed" }))
        );
      expect(draftInput()).toHaveValue(
        source === "draft" ? "新草稿" : source === "post" || source === "verify" ? mixed.text : ""
      );
      expect(posts).toHaveLength(1);
    }
  );

  it.each([
    { serviceId: 42 },
    { inbox: {} },
    { inbox: [null] },
    { inbox: [{ id: 42 }] },
    { invalidJson: true },
  ])("畸形写后读不取稿 %j", async (changes) => {
    await firstPage();
    claimed();
    routes.afterWriteRead = () =>
      "invalidJson" in changes
        ? new Response("{")
        : json({
            ...routes.viewFields,
            sessionId: session,
            bindingToken: binding,
            route: "opencode_native",
            capabilityRevision: "cap-after",
            operationDecisions: { retract: { compatibility: "supported", allowed: true } },
            inbox: [],
            ...changes,
          });
    await act(async () => fireEvent.click(edit()));
    expect(draftInput()).toHaveValue("");
    expect(posts).toHaveLength(1);
  });

  it("两侧都缺地址不授予首建资格", async () => {
    routes.viewFields = { ...physical, serviceUrl: undefined };
    await firstPage();
    claimed({ serviceUrl: undefined });
    await act(async () => fireEvent.click(edit()));
    expect(draftInput()).toHaveValue("");
  });

  it("独立 GET 先看到首建，核对挂起时 SSE 到达，仍须同一 ID 正式取消", async () => {
    await firstPage();
    claimed();
    routes.retract = { actionId: "fixture", state: "unconfirmed" };
    let release!: (r: Response) => void;
    routes.verify = () =>
      new Promise((done) => {
        release = done;
      });
    fireEvent.click(edit());
    await waitFor(() => expect(release).toBeTypeOf("function"));
    act(() => MockEventSource.latest().emit("revision", "2"));
    await waitFor(() => expect(screen.queryByTestId("native-inbox-item")).toBeNull());
    await act(async () =>
      release(
        json({ actionId: postBodies[0].actionId, state: "settled", reasonCode: "inbox_cancelled" })
      )
    );
    expect(draftInput()).toHaveValue(mixed.text);
    expect(readActionAnchors(session)).toEqual([]);
    expect(posts).toHaveLength(1);
  });

  it("先收到未知并看到首次路由，不能凭条目消失取稿，仍可手动核对或放弃", async () => {
    await firstPage();
    claimed();
    routes.retract = { actionId: "fixture", state: "unconfirmed" };
    routes.verify = (actionId) => json({ actionId, state: "unconfirmed" });
    fireEvent.click(edit());
    await waitFor(() => expect(screen.queryByTestId("native-inbox-item")).toBeNull(), {
      timeout: 3500,
    });
    expect(draftInput()).toHaveValue("");
    expect(screen.getByTestId("native-action-verify")).toBeEnabled();
    expect(screen.getByTestId("native-action-abandon")).toBeEnabled();
    expect(readActionAnchors(session).map((a) => a.actionId)).toEqual([postBodies[0].actionId]);
    routes.verify = (actionId) =>
      json({ actionId, state: "settled", reasonCode: "inbox_cancelled" });
    await act(async () => fireEvent.click(screen.getByTestId("native-action-verify")));
    expect(draftInput()).toHaveValue("");
    expect(readActionAnchors(session)).toEqual([]);
    expect(posts).toHaveLength(1);
  });

  it.each([
    [{ routeVersion: undefined }, {}],
    [{ routeVersion: 1 }, { routeVersion: 2 }],
    [{}, { routeVersion: 2 }],
    [{}, { routeVersion: "1" }],
    [{}, { bindingRequired: undefined }],
    [{ bindingRequired: undefined }, {}],
    [{ attributionTrack: undefined }, {}],
    [{}, { attributionTrack: "h02_legacy" }],
    [{}, { routeReasonCode: "OC_WINDOW_SCOPE_SHARED" }],
    [{}, { admissionEvidence: { sharedSession: true } }],
    [{ admissionEvidence: { sharedSession: true } }, {}],
    [{}, { serviceId: "other-service" }],
    [{}, { servicePid: 9103 }],
    [{}, { directory: "/other" }],
    [{}, { capabilityRevision: "" }],
    [{}, { bindingToken: "other-token" }],
    [{}, { operationDecisions: { retract: { allowed: false, compatibility: "supported" } } }],
  ] as const)("不能以版本 1 代签缺证或换目标 %j %j", async (before, after) => {
    routes.viewFields = { ...physical, ...before };
    await firstPage();
    claimed(after);
    await act(async () => fireEvent.click(edit()));
    expect(draftInput()).toHaveValue("");
    expect(posts).toHaveLength(1);
  });

  it.each([
    "legacy",
    "oldHint",
    "host",
    "draft",
    "detach",
    "sameId",
    "refusal",
    "version2",
    "abandon",
  ])("首建回执迟到保护 %s", async (scenario) => {
    if (scenario === "oldHint")
      routes.inbox = [{ ...firstItem, retractReceiptAvailable: undefined }];
    const mounted = await firstPage(scenario === "legacy" ? "" : "first-window");
    await hangFirst();
    claimed();
    if (scenario === "host") mounted.rerender(physicalPanel("first-window", "another-host"));
    if (scenario === "draft") fireEvent.change(draftInput(), { target: { value: "新输入" } });
    if (scenario === "detach") {
      mounted.rerender(physicalPanel("first-window", firstHost, true));
      mounted.rerender(physicalPanel());
    }
    if (scenario === "sameId")
      routes.inbox = [{ ...firstItem, text: "更新后的同 ID", objectRevision: "next-item" }];
    if (scenario === "refusal")
      routes.afterWriteRead = () => json({ error: "OC_BINDING_STALE" }, 409);
    if (scenario === "version2") {
      act(() => MockEventSource.latest().emit("revision", "2"));
      await waitFor(() => expect(screen.queryByTestId("native-inbox-item")).toBeNull());
      claimed({ routeVersion: 2 }, [{ ...firstItem, id: "other", text: "再次重选" }]);
      routes.viewRevision = 3;
      act(() => MockEventSource.latest().emit("revision", "3"));
      await screen.findByText("再次重选");
    }
    if (scenario === "abandon") {
      fireEvent.click(screen.getByTestId("native-action-abandon"));
      await waitFor(() => expect(readActionAnchors(session)).toEqual([]));
    }
    await finishFirst();
    expect(draftInput()).toHaveValue(scenario === "draft" ? "新输入" : "");
    expect(posts).toHaveLength(1);
  });

  it.each(["preview", "sameToken"])("用户发起重选后即使 %s 失败也不续用旧意图", async (kind) => {
    routes.actionRows = [
      {
        actionId: "prior",
        operation: "send",
        state: "acknowledged",
        nativeId: "other",
        runtimeDead: true,
      },
    ];
    routes.preview = vi.fn(() =>
      kind === "preview"
        ? json({ error: "OC_RUNTIME_UNVERIFIED" }, 409)
        : json({
            sessionId: session,
            candidate: {
              sessionId: session,
              bindingToken: binding,
              serviceId: physical.serviceId,
              directory: physical.directory,
              pid: physical.servicePid,
              startedAtMs: 10,
            },
            previewToken: "preview",
            expiresAtMs: 10000,
            previousRoute: null,
          })
    );
    routes.reselect = vi.fn(() => json({ error: "OC_ACTION_CONFLICT" }, 409));
    await firstPage();
    await hangFirst();
    await act(async () =>
      fireEvent.click(await screen.findByTestId("native-reselect-owned-button"))
    );
    expect(routes.preview).toHaveBeenCalledTimes(1);
    if (kind === "sameToken") expect(routes.reselect).toHaveBeenCalledTimes(1);
    claimed();
    await finishFirst();
    expect(draftInput()).toHaveValue("");
    expect(posts).toHaveLength(1);
  });

  it.each(["allowed", "binding", "denied"])(
    "独立核对已读到首建但面板仍在等刷新，旧行不能发第二次，更新后异项可操作 %s",
    async (mode) => {
      const next = { ...firstItem, id: "another", text: "新待发项", objectRevision: "obj-next" };
      await firstPage();
      claimed({}, [next]);
      let release!: (response: Response) => void;
      const fresh = {
        ...routes.viewFields,
        sessionId: session,
        bindingToken: binding,
        route: "opencode_native",
        capabilityRevision: "cap-after",
        revision: 2,
        complete: true,
        runtimeState: "ready",
        pending: [],
        messages: [],
        files: {},
        inbox: [next],
        capabilities: { retract: { allowed: true, evidence: "delete" } },
        operationDecisions: {
          retract: { compatibility: "supported", allowed: true },
          send: { compatibility: "supported", allowed: true },
        },
      };
      routes.afterWriteRead = () => {
        routes.afterWriteRead = () =>
          new Promise((resolve) => {
            release = resolve;
          });
        return json({
          ...fresh,
          bindingRequired: mode === "binding",
          operationDecisions:
            mode === "denied"
              ? { retract: { compatibility: "supported", allowed: false } }
              : fresh.operationDecisions,
        });
      };
      await act(async () => fireEvent.click(edit()));
      expect(release).toBeTypeOf("function");
      expect(draftInput()).toHaveValue(mode === "allowed" ? mixed.text : "");
      expect(screen.queryByTestId("inbox-reedit-msg_mixed")).toBeNull();
      expect(screen.queryByTestId("native-inbox-retract")).toBeNull();
      await act(async () => release(json(fresh)));
      expect(screen.getByTestId("inbox-reedit-another")).toBeEnabled();
      expect(posts).toHaveLength(1);
    }
  );

  it("版本首次推进后切换窗口再返回，旧撤回不能恢复已丢失的取稿意图", async () => {
    const mounted = await firstPage();
    await hangFirst();
    claimed();
    act(() => MockEventSource.latest().emit("revision", "2"));
    await waitFor(() => expect(screen.queryByTestId("native-inbox-item")).toBeNull());
    mounted.rerender(physicalPanel("another-window"));
    await act(async () => {});
    mounted.rerender(physicalPanel());
    await act(async () => {});
    await finishFirst();
    expect(draftInput()).toHaveValue("");
    expect(posts).toHaveLength(1);
  });

  it.each(["wrong-id", "wrong-item", "delivered"])(
    "首建后的正式结果仍须是同项取消 %s",
    async (scenario) => {
      await firstPage();
      await hangFirst();
      claimed();
      routes.verify = (actionId) => json({ actionId, state: "unconfirmed" });
      await act(async () =>
        releaseRetract?.(
          json({
            actionId: scenario === "wrong-id" ? "different" : postBodies[0].actionId,
            state: "settled",
            nativeId: scenario === "wrong-item" ? "different" : null,
            reasonCode: scenario === "delivered" ? "delivered_before_retract" : "inbox_cancelled",
          })
        )
      );
      await waitFor(() => expect(screen.queryByTestId("native-inbox-item")).toBeNull(), {
        timeout: 3500,
      });
      expect(draftInput()).toHaveValue("");
      expect(posts).toHaveLength(1);
      if (scenario === "wrong-id")
        expect(readActionAnchors(session).map((a) => a.actionId)).toEqual([postBodies[0].actionId]);
    }
  );
});

describe("原设备找回上次撤回", () => {
  const actionId = "act_lost";
  const row = { actionId, state: "unconfirmed" } as const;
  const result = { kind: "inbox_retract_review", items: [row] };
  const find = () => screen.getByTestId("inbox-review-find");
  const calls = (path: string) =>
    vi.mocked(fetch).mock.calls.filter(([url]) => String(url).includes(path));
  async function mount() {
    routes.inbox = [{ ...mixed, retractBlock: "own_pending" }];
    routes.viewFields ??= {
      readCapabilities: { readActionList: true, verifyAction: true, confirmUnknown: true },
    };
    routes.review ??= () => json(result);
    routes.actionRead ??= row;
    installServer();
    const mounted = render(panel());
    await screen.findByTestId("native-inbox-retract-blocked");
    return mounted;
  }
  it("丢锚后仅主动按当前原项找回，原号核对不取稿，解除后仍须另行点击", async () => {
    await mount();
    expect(calls("retractItemId")).toHaveLength(0);
    fireEvent.change(draftInput(), { target: { value: "保留新稿" } });
    fireEvent.click(find());
    const verify = await screen.findByTestId("inbox-review-verify");
    const [[url, init]] = calls("retractItemId");
    expect(String(url)).toBe(
      `/m/api/v1/opencode/actions?sessionId=${session}&windowIdentity=window-A&retractItemId=msg_mixed`
    );
    expect(init?.cache).toBe("no-store");
    expect(new Headers(init?.headers).get("x-opencode-expected-binding")).toBe(binding);
    expect(new Headers(init?.headers).get("x-opencode-object-revision")).toBe(mixed.objectRevision);
    expect(calls("/verify")).toHaveLength(0);
    expect(calls("/abandon-unconfirmed")).toHaveLength(0);
    expect(readActionAnchors(session)).toEqual([]);
    routes.verify = (id) => json({ actionId: id, state: "settled", reasonCode: "inbox_cancelled" });
    routes.viewRevision = 2;
    routes.inbox = [mixed];
    fireEvent.click(verify);
    await screen.findByTestId("native-inbox-retract");
    expect(calls("/act_lost/verify")).toHaveLength(1);
    expect(draftInput()).toHaveValue("保留新稿");
    expect(posts).toEqual([]);
    routes.inbox = [];
    fireEvent.click(retract());
    await waitFor(() => expect(posts).toHaveLength(1));
    expect(postBodies[0].actionId).not.toBe(actionId);
    await waitFor(() => expect(screen.queryByTestId("native-inbox-item")).toBeNull());
  });
  it.each([
    [[{ ...row, operation: "retract" }]],
    [{ ...result, kind: "wrong" }],
    [{ ...result, extra: true }],
    [{ ...result, items: [{ ...row, deviceId: "not-ours" }] }],
    [{ ...result, items: [{ ...row, state: "queued" }] }],
    [{ ...result, items: [{ ...row, actionId: "../foreign" }] }],
    [{ ...result, items: [row, row] }],
    [null],
  ])("拒绝旧清单或畸形找回响应 %o，允许手动重试", async (body) => {
    routes.review = () => json(body);
    await mount();
    fireEvent.click(find());
    await screen.findByText(/无法核实上次撤回/);
    expect(calls("/act_lost")).toHaveLength(0);
    expect(screen.queryByTestId("inbox-review-abandon")).toBeNull();
    routes.review = () => json(result);
    fireEvent.click(find());
    await screen.findByTestId("inbox-review-verify");
  });
  it.each(["cached", "denied", "busy", "empty", "wrong-id", "abandoned", "invalid"] as const)(
    "失效或无阻断记录 %s 不能处置",
    async (kind) => {
      if (kind === "cached")
        routes.review = () =>
          new Response(JSON.stringify(result), {
            headers: { Age: "20", "cache-control": "no-store" },
          });
      if (kind === "denied" || kind === "busy")
        routes.review = () => json(result, kind === "busy" ? 503 : 403);
      if (kind === "empty") routes.review = () => json({ ...result, items: [] });
      if (kind === "wrong-id") routes.actionRead = { ...row, actionId: "act_else" };
      if (kind === "abandoned") routes.actionRead = { ...row, reasonCode: "user_abandoned" };
      if (kind === "invalid") routes.actionReadStatus = 403;
      await mount();
      fireEvent.click(find());
      await screen.findByText(/无法核实上次撤回|原记录已变化|本设备已放弃/);
      expect(screen.queryByTestId("inbox-review-verify")).toBeNull();
      expect(screen.queryByTestId("inbox-review-abandon")).toBeNull();
      expect(calls("/abandon-unconfirmed")).toHaveLength(0);
      expect(posts).toEqual([]);
    }
  );
  it.each(["dispatching", "acknowledged", "unconfirmed"] as const)(
    "在飞仅允许核对，已受理或未知须确认放弃 %s",
    async (state) => {
      routes.actionRead = { ...row, state };
      routes.review = () => json({ ...result, items: [routes.actionRead] });
      await mount();
      fireEvent.click(find());
      await screen.findByTestId("inbox-review-verify");
      if (state === "dispatching") {
        expect(screen.queryByTestId("inbox-review-abandon")).toBeNull();
        expect(screen.queryByTestId("inbox-review-confirm")).toBeNull();
        await screen.findByText(/正在派发/);
        routes.verify = () => json(row);
        fireEvent.click(screen.getByTestId("inbox-review-verify"));
        await screen.findByTestId("inbox-review-abandon");
        routes.actionRead = row;
      }
      vi.mocked(window.confirm).mockReturnValueOnce(false);
      fireEvent.click(screen.getByTestId("inbox-review-abandon"));
      expect(calls("/abandon-unconfirmed")).toHaveLength(0);
      routes.inbox = [mixed];
      routes.viewRevision = 2;
      fireEvent.click(screen.getByTestId("inbox-review-abandon"));
      await screen.findByTestId("native-inbox-retract");
      expect(calls("/act_lost/abandon-unconfirmed")).toHaveLength(1);
      expect(readActionAnchors(session)).toEqual([]);
      expect(posts).toEqual([]);
    }
  );
  it.each([true, false])("仅原号死代证据及明确权限共同允许确认 %s", async (confirmUnknown) => {
    routes.viewFields = {
      readCapabilities: { readActionList: true, verifyAction: true, confirmUnknown },
    };
    routes.actionRead = { ...row, runtimeDead: true };
    await mount();
    fireEvent.click(find());
    await screen.findByTestId("inbox-review-verify");
    if (!confirmUnknown) {
      expect(screen.queryByTestId("inbox-review-confirm")).toBeNull();
      return;
    }
    routes.inbox = [mixed];
    routes.viewRevision = 2;
    fireEvent.click(screen.getByTestId("inbox-review-confirm"));
    await screen.findByTestId("native-inbox-retract");
    expect(calls("/act_lost/confirm-unknown")).toHaveLength(1);
    expect(posts).toEqual([]);
  });
  it.each(["closed", "dispatching", "denied", "pairing", "detached"])(
    "放弃前再次读原号，确认时发生 %s 不发处置",
    async (kind) => {
      const mounted = await mount();
      fireEvent.click(find());
      await screen.findByTestId("inbox-review-abandon");
      vi.mocked(window.confirm).mockImplementationOnce(() => {
        if (kind === "closed")
          routes.actionRead = { ...row, state: "settled", reasonCode: "inbox_cancelled" };
        if (kind === "dispatching") routes.actionRead = { ...row, state: "dispatching" };
        if (kind === "denied") routes.actionReadStatus = 409;
        if (kind === "pairing") advancePairingEpoch();
        if (kind === "detached") mounted.rerender(panel(true));
        return true;
      });
      await act(async () => fireEvent.click(screen.getByTestId("inbox-review-abandon")));
      expect(calls("/abandon-unconfirmed")).toHaveLength(0);
      expect(screen.queryByTestId("inbox-review-abandon")).toBeNull();
      expect(draftInput()).toHaveValue("");
    }
  );
  it.each(["window", "binding", "revision", "detached", "pairing", "owner"])(
    "找回在途变更 %s 迟到结果不展示",
    async (kind) => {
      let release!: (r: Response) => void;
      routes.review = () =>
        new Promise((resolve) => {
          release = resolve;
        });
      const mounted = await mount();
      fireEvent.click(find());
      if (kind === "window")
        mounted.rerender(<OpenCodeNativePanel sessionId={session} windowIdentity="window-B" />);
      if (kind === "pairing") act(() => advancePairingEpoch());
      if (kind === "detached") {
        mounted.rerender(panel(true));
        mounted.rerender(panel());
        expect(screen.queryByTestId("inbox-review-find")).toBeNull();
      }
      if (kind === "binding") routes.bindingToken = "bind-new";
      if (kind === "revision")
        routes.inbox = [{ ...mixed, retractBlock: "own_pending", objectRevision: "new" }];
      if (kind === "owner") routes.inbox = [{ ...mixed, retractBlock: "other_pending" }];
      routes.viewRevision = 2;
      await act(async () => MockEventSource.latest().emit("revision", "2"));
      await act(async () => release(json(result)));
      expect(calls("/act_lost")).toHaveLength(0);
      expect(screen.queryByTestId("inbox-review-verify")).toBeNull();
      if (kind === "detached") expect(find()).toBeEnabled();
      if (kind === "owner") expect(screen.queryByTestId("inbox-review-find")).toBeNull();
    }
  );
  it.each([
    { readActionList: false, verifyAction: true },
    { readActionList: true, verifyAction: false },
    {},
  ])("缺失必要读取能力 %o 不找回", async (readCapabilities) => {
    routes.viewFields = { readCapabilities };
    await mount();
    expect(screen.queryByTestId("inbox-review-find")).toBeNull();
    expect(calls("retractItemId")).toHaveLength(0);
  });
  it("逐窗已列原号不重复挂载，另一窗锚不迁移", async () => {
    routes.actionRows = [{ ...row, operation: "retract" }];
    await mount();
    await screen.findByTestId("native-action-verify");
    fireEvent.click(find());
    await screen.findByText(/请在未确认动作/);
    expect(screen.queryByTestId("inbox-review-verify")).toBeNull();
    cleanup();
    resetActionAnchorMemoryForTests();
    addActionAnchor(session, {
      actionId,
      kind: "retract",
      targetId: mixed.id,
      windowIdentity: "window-old",
    });
    const saved = readActionAnchors(session);
    await mount();
    fireEvent.click(find());
    await screen.findByTestId("inbox-review-verify");
    routes.inbox = [mixed];
    routes.viewRevision = 2;
    fireEvent.click(screen.getByTestId("inbox-review-abandon"));
    await screen.findByTestId("native-inbox-retract");
    expect(readActionAnchors(session)).toEqual(saved);
    expect(draftInput()).toHaveValue("");
  });
  it.each([true, false])(
    "写后未知刷新，保留本地锚 %s 时复用原入口，丢锚时主动发现",
    async (preserve) => {
      routes.retract = { ...row };
      await mountedWindow();
      fireEvent.click(edit());
      await screen.findByTestId("native-reedit-notice");
      const old = String(postBodies[0].actionId);
      expect(readActionAnchors(session).map((a) => a.actionId)).toEqual([old]);
      cleanup();
      resetActionAnchorMemoryForTests();
      if (!preserve) sessionStorage.clear();
      routes.review = () => json({ ...result, items: [{ ...row, actionId: old }] });
      routes.actionRead = { ...row, actionId: old };
      await mount();
      if (preserve) {
        expect(screen.queryByTestId("inbox-review-find")).toBeNull();
        await screen.findByTestId("native-action-abandon");
      } else {
        fireEvent.click(find());
        await screen.findByTestId("inbox-review-abandon");
      }
      routes.inbox = [mixed];
      routes.viewRevision = 2;
      fireEvent.click(
        screen.getByTestId(preserve ? "native-action-abandon" : "inbox-review-abandon")
      );
      await screen.findByTestId("native-inbox-retract");
      expect(calls(`/${old}/abandon-unconfirmed`)).toHaveLength(1);
      expect(draftInput()).toHaveValue("");
      expect(readActionAnchors(session)).toEqual([]);
      expect(posts).toHaveLength(1);
      routes.retract = { ...row, state: "settled", reasonCode: "inbox_cancelled" };
      routes.inbox = [];
      fireEvent.click(retract());
      await waitFor(() => expect(posts).toHaveLength(2));
      expect(postBodies[1].actionId).not.toBe(old);
      await waitFor(() => expect(screen.queryByTestId("native-inbox-item")).toBeNull());
    }
  );
  it("核对在途条目已由其他操作收敛，迟到未知不复活入口或取稿", async () => {
    let finish!: (r: Response) => void;
    routes.verify = () =>
      new Promise((resolve) => {
        finish = resolve;
      });
    await mount();
    fireEvent.click(find());
    fireEvent.click(await screen.findByTestId("inbox-review-verify"));
    routes.inbox = [mixed];
    routes.viewRevision = 2;
    act(() => MockEventSource.latest().emit("revision", "2"));
    await screen.findByTestId("native-inbox-retract");
    await act(async () => finish(json(row)));
    expect(screen.queryByTestId("inbox-review-abandon")).toBeNull();
    expect(draftInput()).toHaveValue("");
    expect(posts).toEqual([]);
  });
  it("读超时恢复手动入口，旧响应不能覆盖第二次找回", async () => {
    let finish!: (r: Response) => void;
    routes.review = () =>
      new Promise((resolve) => {
        finish = resolve;
      });
    await mount();
    vi.useFakeTimers();
    try {
      fireEvent.click(find());
      await act(async () => vi.advanceTimersByTimeAsync(15001));
      expect(find()).toBeEnabled();
      expect(screen.getByText(/无法核实上次撤回/)).toBeVisible();
      routes.review = () => json(result);
      await act(async () => fireEvent.click(find()));
      await act(async () => finish(json({ ...result, items: [] })));
      expect(screen.getByTestId("inbox-review-verify")).toBeEnabled();
      expect(posts).toEqual([]);
    } finally {
      vi.useRealTimers();
    }
  });
  it.each(["OC_UNAUTHORIZED", "OC_GENERATION_MISMATCH", "OC_BINDING_STALE"])(
    "原记录原因 %s 不等于本次拒读，仍可按原号核对和明确放弃",
    async (reasonCode) => {
      routes.actionRead = { ...row, reasonCode };
      routes.verify = () => json(routes.actionRead);
      await mount();
      fireEvent.click(find());
      fireEvent.click(await screen.findByTestId("inbox-review-verify"));
      await screen.findByText(/原操作仍待核实/);
      routes.inbox = [mixed];
      routes.viewRevision = 2;
      fireEvent.click(screen.getByTestId("inbox-review-abandon"));
      await screen.findByTestId("native-inbox-retract");
      expect(calls("/act_lost/abandon-unconfirmed")).toHaveLength(1);
      expect(posts).toEqual([]);
    }
  );
  it("已证原项可读但共享窗未放行新写时仍可按本人原号核对", async () => {
    routes.deny = true;
    routes.viewFields = {
      routeReasonCode: "OC_WINDOW_SCOPE_SHARED",
      readCapabilities: { readActionList: true, verifyAction: true },
    };
    await mount();
    fireEvent.click(find());
    await screen.findByTestId("inbox-review-verify");
    expect(screen.queryByTestId("native-inbox-retract")).toBeNull();
    expect(posts).toEqual([]);
  });
  describe("精确找回复审", () => {
    it.each(["find", "read"])("%s 只接受明确无缓存响应", async (step) => {
      await mount();
      for (const value of [
        null,
        "private",
        "s-maxage=60",
        "max-age=060",
        "no-store, public",
        "no-store, max-age=60",
        "no-store, s-maxage=1",
        "no-store=bad",
      ]) {
        const bad = () =>
          new Response(JSON.stringify(step === "read" ? row : result), {
            headers: value ? { "cache-control": value } : {},
          });
        if (step === "read") routes.readResponse = bad;
        else routes.review = bad;
        await act(async () => fireEvent.click(find()));
        expect(screen.queryByTestId("inbox-review-abandon"), String(value)).toBeNull();
        expect(screen.getByText(/无法核实上次撤回/)).toBeVisible();
      }
    });
    it.each(["revoked_pending", "other_pending", "unavailable"] as const)(
      "仅失效属主提供既有匿名核对 %s",
      async (retractBlock) => {
        routes.inbox = [{ ...mixed, retractBlock }];
        installServer();
        render(panel());
        await screen.findByTestId("native-inbox-retract-blocked");
        expect(calls("/revoked-archive")).toHaveLength(0);
        if (retractBlock === "revoked_pending") {
          fireEvent.click(screen.getByTestId("oc-archive-review"));
          await screen.findByTestId("oc-archive-none");
          expect(calls("/revoked-archive")).toHaveLength(1);
          expect(calls("/revoked-archive")[0][1]?.method).toBe("GET");
        } else expect(screen.queryByTestId("oc-archive-review")).toBeNull();
        expect(posts).toEqual([]);
      }
    );
    it("失效属主无原窗归档资格只显示桌面处理", async () => {
      routes.inbox = [{ ...mixed, retractBlock: "revoked_pending" }];
      routes.viewFields = { bindingRequired: true };
      installServer();
      render(panel());
      await screen.findByTestId("native-inbox-retract-blocked");
      expect(screen.queryByTestId("oc-archive-review")).toBeNull();
      expect(screen.getByTestId("oc-archive-desktop")).toBeVisible();
      expect(calls("/revoked-archive")).toHaveLength(0);
    });
    it("原撤回结果未知时死代确认不声称已经受理", async () => {
      routes.actionRead = { ...row, runtimeDead: true };
      await mount();
      fireEvent.click(find());
      vi.mocked(window.confirm).mockReturnValue(false);
      fireEvent.click(await screen.findByTestId("inbox-review-confirm"));
      expect(window.confirm).toHaveBeenCalledWith(expect.stringMatching(/撤回.*未知.*重发/));
      expect(window.confirm).not.toHaveBeenCalledWith(expect.stringMatching(/已受理/));
      expect(calls("/confirm-unknown")).toHaveLength(0);
    });
    it("本人放弃提示在屏障消失后仍在，原项替换即消失", async () => {
      await mount();
      fireEvent.click(find());
      const abandon = await screen.findByTestId("inbox-review-abandon");
      routes.inbox = [mixed];
      routes.viewRevision = 2;
      fireEvent.click(abandon);
      await screen.findByTestId("native-inbox-retract");
      expect(screen.getByText(/本设备已放弃等待/)).toBeVisible();
      routes.inbox = [{ ...mixed, objectRevision: "replaced", text: "替换原项" }];
      routes.viewRevision = 3;
      act(() => MockEventSource.latest().emit("revision", "3"));
      await screen.findByText("替换原项");
      expect(screen.queryByText(/本设备已放弃等待/)).toBeNull();
    });
    async function listedPair(dispatching = false) {
      const pending = { ...mixed, retractBlock: "own_pending" } as const;
      routes.inbox = [pending, { ...pending, id: "msg_other", objectRevision: "rev-other" }];
      routes.actionRows = [
        { ...row, operation: "retract", actionId: "act_other" },
        {
          ...row,
          operation: "retract",
          ...(dispatching ? { state: "not_sent", runtimeDead: true } : {}),
        },
      ];
      routes.review = () =>
        json(dispatching ? { ...result, items: [{ ...row, state: "dispatching" }] } : result);
      routes.readResponse = (id) =>
        json({ ...row, actionId: id, ...(dispatching ? { state: "dispatching" } : {}) });
      routes.viewFields = {
        readCapabilities: { readActionList: true, verifyAction: true, confirmUnknown: true },
      };
      installServer();
      const mounted = render(panel());
      await waitFor(() => expect(screen.getAllByTestId("native-action-anchor")).toHaveLength(2));
      fireEvent.click(screen.getAllByTestId("inbox-review-find")[0]);
      const anchors = screen.getAllByTestId("native-action-anchor");
      expect(anchors[1]).toHaveAttribute("data-action-id", actionId);
      await within(anchors[1]).findByText(/队列第 1 项/);
      expect(anchors[0]).not.toHaveTextContent(/队列第 1 项/);
      expect(screen.getAllByTestId("native-action-verify")).toHaveLength(2);
      expect(screen.queryByTestId("inbox-review-verify")).toBeNull();
      expect(screen.queryByTestId("inbox-review-abandon")).toBeNull();
      return { mounted, target: within(anchors[1]) };
    }
    it.each([
      "verify",
      "abandon",
      "cancel",
      "dispatching",
      "closed",
      "denied",
      "detached",
      "pairing",
    ])("同窗两项丢锚逆序列表，按被选原行处置 %s", async (kind) => {
      const { mounted, target } = await listedPair();
      routes.verify = (id) => json({ ...row, actionId: id });
      if (kind === "verify") {
        await act(async () => fireEvent.click(target.getByTestId("native-action-verify")));
        expect(calls("/act_lost/verify")).toHaveLength(1);
      } else {
        vi.mocked(window.confirm).mockImplementationOnce(() => {
          if (kind === "dispatching")
            routes.readResponse = () => json({ ...row, state: "dispatching" });
          if (kind === "closed") routes.readResponse = () => json({ ...row, state: "settled" });
          if (kind === "denied") routes.readResponse = () => json(row, 403);
          if (kind === "detached") mounted.rerender(panel(true));
          if (kind === "pairing") advancePairingEpoch();
          return kind !== "cancel";
        });
        await act(async () => fireEvent.click(target.getByTestId("native-action-abandon")));
        expect(window.confirm).toHaveBeenCalledWith(expect.stringMatching(/队列第 1 项/));
        expect(calls("/act_lost/abandon-unconfirmed")).toHaveLength(kind === "abandon" ? 1 : 0);
      }
      expect(calls("/act_other/abandon-unconfirmed")).toHaveLength(0);
      expect(calls("/act_other/verify")).toHaveLength(0);
      expect(readActionAnchors(session)).toEqual([]);
      expect(posts).toEqual([]);
    });
    it("同窗连续定位两项分别保留正确关联，队列换序使两个旧位置失效", async () => {
      await listedPair();
      routes.review = () => json({ ...result, items: [{ ...row, actionId: "act_other" }] });
      fireEvent.click(screen.getAllByTestId("inbox-review-find")[1]);
      await screen.findByText(/OpenCode 队列第 2 项/);
      const anchors = screen.getAllByTestId("native-action-anchor");
      expect(anchors[1]).toHaveTextContent(/队列第 1 项/);
      expect(anchors[0]).toHaveTextContent(/队列第 2 项/);
      routes.inbox = routes.inbox!.slice().reverse();
      routes.viewRevision = 2;
      await act(async () => MockEventSource.latest().emit("revision", "2"));
      expect(screen.queryByText(/OpenCode 队列第 [12] 项/)).toBeNull();
      expect(calls("/abandon-unconfirmed")).toHaveLength(0);
    });
    it("定位行确认前拒读，重新找回能再次安全处置", async () => {
      const { target } = await listedPair();
      routes.readResponse = () => json(row, 403);
      await act(async () => fireEvent.click(target.getByTestId("native-action-abandon")));
      expect(calls("/abandon-unconfirmed")).toHaveLength(0);
      routes.readResponse = () => json(row);
      await act(async () => fireEvent.click(screen.getAllByTestId("inbox-review-find")[0]));
      expect(target.getByTestId("native-action-abandon")).toBeEnabled();
      expect(target.getByText(/队列第 1 项/)).toBeVisible();
    });
    it("定位后换绑或队列换位使确认前的单读回复失效", async () => {
      const { target } = await listedPair();
      let finish!: (r: Response) => void;
      routes.readResponse = () =>
        new Promise<Response>((resolve) => {
          finish = resolve;
        });
      fireEvent.click(target.getByTestId("native-action-abandon"));
      routes.inbox = routes.inbox!.slice().reverse();
      routes.viewRevision = 2;
      await act(async () => MockEventSource.latest().emit("revision", "2"));
      await act(async () => finish(json(row)));
      expect(screen.queryByText(/OpenCode 队列第 1 项/)).toBeNull();
      expect(calls("/abandon-unconfirmed")).toHaveLength(0);
    });
    it("两项并发找回，先点的迟回不覆盖后点项的定位，等值重读保留匹配", async () => {
      await listedPair();
      let finish!: (r: Response) => void;
      routes.review = () =>
        new Promise((resolve) => {
          finish = resolve;
        });
      fireEvent.click(screen.getAllByTestId("inbox-review-find")[0]);
      routes.review = () => json({ ...result, items: [{ ...row, actionId: "act_other" }] });
      fireEvent.click(screen.getAllByTestId("inbox-review-find")[1]);
      const latest = await screen.findByText(/OpenCode 队列第 2 项/);
      expect(latest).toHaveFocus();
      await act(async () => finish(json(result)));
      expect(latest).toHaveFocus();
      expect(screen.getByText(/OpenCode 队列第 1 项/)).toBeVisible();
      await act(async () => MockEventSource.latest().emit("revision", "2"));
      expect(screen.getByText(/OpenCode 队列第 1 项/)).toBeVisible();
      expect(screen.getByText(/OpenCode 队列第 2 项/)).toBeVisible();
    });
    it("定位行放弃只收口原号，放弃说明跨刷新保留，另一条仍可核对", async () => {
      const { target } = await listedPair();
      routes.inbox = [mixed, routes.inbox![1]];
      routes.viewRevision = 2;
      routes.actionRows = [{ ...row, operation: "retract", actionId: "act_other" }];
      fireEvent.click(target.getByTestId("native-action-abandon"));
      await screen.findByTestId("native-inbox-retract");
      expect(screen.getByTestId("native-action-anchor")).toHaveAttribute(
        "data-action-id",
        "act_other"
      );
      expect(screen.getByTestId("native-action-verify")).toBeEnabled();
      expect(screen.getByText(/本设备已放弃等待/)).toBeVisible();
      expect(calls("/act_lost/abandon-unconfirmed")).toHaveLength(1);
      expect(calls("/act_other/abandon-unconfirmed")).toHaveLength(0);
    });
    describe("原号保护", () => {
      it.each([
        "pending",
        "denied",
        "busy",
        "empty",
        "order",
        "permission",
        "binding",
        "dispatching",
      ])("位置失效 %s 时不恢复普通行直接处置", async (kind) => {
        const { target } = await listedPair(kind === "dispatching");
        if (kind === "dispatching")
          expect(target.queryByTestId("native-action-abandon")).toBeNull();
        if (["order", "permission", "binding"].includes(kind)) {
          if (kind === "order") routes.inbox = routes.inbox!.slice().reverse();
          if (kind === "permission")
            routes.viewFields = {
              readCapabilities: { readActionList: true, verifyAction: true, confirmUnknown: false },
            };
          if (kind === "binding") routes.bindingToken = "new-binding";
          routes.viewRevision = 2;
          await act(async () => MockEventSource.latest().emit("revision", "2"));
        } else {
          routes.review = () =>
            kind === "pending"
              ? new Promise<Response>(() => {})
              : kind === "empty"
                ? json({ ...result, items: [] })
                : json(result, kind === "busy" ? 503 : 403);
          await act(async () => fireEvent.click(screen.getAllByTestId("inbox-review-find")[0]));
        }
        const direct = target.queryByTestId("native-action-abandon");
        if (direct) await act(async () => fireEvent.click(direct));
        expect(calls("/act_lost/abandon-unconfirmed")).toHaveLength(0);
        expect(target.queryByTestId("native-action-confirm-unknown")).toBeNull();
        expect(target.queryByTestId("native-action-abandon")).toBeNull();
        expect(target.getByTestId("native-action-verify")).toBeEnabled();
        expect(target.getByText(/重新找回/)).toBeVisible();
        expect(calls("/act_other/verify")).toHaveLength(0);
      });
      it("原项消失后核对仍在飞，重读原号恢复明确确认且再读后才放弃", async () => {
        const { target } = await listedPair(true);
        routes.inbox = [];
        routes.viewRevision = 2;
        await act(async () => MockEventSource.latest().emit("revision", "2"));
        routes.verify = () => json({ ...row, state: "dispatching" });
        await act(async () => fireEvent.click(target.getByTestId("native-action-verify")));
        expect(target.queryByTestId("native-action-abandon")).toBeNull();
        routes.readResponse = () => json({ ...row, runtimeDead: true });
        await act(async () => fireEvent.click(target.getByTestId("inbox-review-read")));
        expect(target.getByTestId("native-action-confirm-unknown")).toBeEnabled();
        vi.mocked(window.confirm).mockReturnValueOnce(false);
        await act(async () => fireEvent.click(target.getByTestId("native-action-abandon")));
        expect(calls("/act_lost/abandon-unconfirmed")).toHaveLength(0);
        const reads = calls("/act_lost").length;
        await act(async () => fireEvent.click(target.getByTestId("native-action-abandon")));
        expect(calls("/act_lost")).toHaveLength(reads + 2);
        expect(calls("/act_lost/abandon-unconfirmed")).toHaveLength(1);
        expect(calls("/act_other/abandon-unconfirmed")).toHaveLength(0);
        expect(screen.getAllByTestId("native-action-anchor")).toHaveLength(1);
      });
      it("再次找回同号已结束，退出原位且不触碰另一项", async () => {
        const { target } = await listedPair();
        routes.readResponse = () => json({ ...row, state: "settled" });
        await act(async () => fireEvent.click(screen.getAllByTestId("inbox-review-find")[0]));
        expect(target.queryByTestId("native-action-abandon")).toBeNull();
        expect(screen.getByTestId("native-action-anchor")).toHaveAttribute(
          "data-action-id",
          "act_other"
        );
        expect(calls("/abandon-unconfirmed")).toHaveLength(0);
      });
      it("上次放弃说明保留到新撤回真正落锚，在飞时不能与旧说明冲突", async () => {
        await mount();
        fireEvent.click(find());
        const abandon = await screen.findByTestId("inbox-review-abandon");
        routes.inbox = [mixed];
        routes.viewRevision = 2;
        fireEvent.click(abandon);
        await screen.findByTestId("native-inbox-retract");
        vi.mocked(window.confirm).mockReturnValueOnce(false);
        fireEvent.click(retract());
        expect(screen.getByText(/本设备已放弃等待/)).toBeVisible();
        routes.retractHang = true;
        fireEvent.click(retract());
        await waitFor(() => expect(posts).toHaveLength(1));
        expect(readActionAnchors(session)).toHaveLength(1);
        expect(screen.queryByText(/本设备已放弃等待/)).toBeNull();
        await act(async () => releaseRetract?.(json({ ...row, actionId: postBodies[0].actionId })));
        expect(screen.queryByText(/本设备已放弃等待/)).toBeNull();
      });
      it("只有明确的另一阻挡原号能退役同项放弃提示", async () => {
        await mount();
        fireEvent.click(find());
        const abandon = await screen.findByTestId("inbox-review-abandon");
        routes.inbox = [mixed];
        routes.viewRevision = 2;
        fireEvent.click(abandon);
        await screen.findByTestId("native-inbox-retract");
        routes.inbox = [{ ...mixed, retractBlock: "own_pending" }];
        routes.viewRevision = 3;
        await act(async () => MockEventSource.latest().emit("revision", "3"));
        expect(screen.getByText(/本设备已放弃等待/)).toBeVisible();
        const next = { ...row, actionId: "act_new" };
        routes.review = () => json({ ...result, items: [next] });
        routes.actionRead = next;
        fireEvent.click(find());
        await screen.findByTestId("inbox-review-abandon");
        expect(screen.queryByText(/本设备已放弃等待/)).toBeNull();
      });
      it("找回后原号 A 已放弃、同项 B 仍在阻挡，不把 A 的结果冒充 B", async () => {
        const next = { ...row, actionId: "act_new" };
        routes.review = () => json({ ...result, items: [row, next] });
        routes.readResponse = (id) =>
          json(id === actionId ? { ...row, reasonCode: "user_abandoned" } : next);
        await mount();
        fireEvent.click(find());
        await screen.findByTestId("inbox-review-abandon");
        expect(screen.queryByText(/本设备已放弃等待/)).toBeNull();
      });
      it("原号保护在重找失败后仍可恢复同号，派发时不能放弃", async () => {
        const { target } = await listedPair(true);
        routes.review = () => json(result, 503);
        await act(async () => fireEvent.click(screen.getAllByTestId("inbox-review-find")[0]));
        expect(target.queryByTestId("native-action-abandon")).toBeNull();
        routes.review = () => json(result);
        routes.readResponse = () => json(row);
        await act(async () => fireEvent.click(screen.getAllByTestId("inbox-review-find")[0]));
        expect(target.getByText(/队列第 1 项/)).toBeVisible();
        routes.readResponse = () => json({ ...row, state: "dispatching" });
        await act(async () => fireEvent.click(target.getByTestId("native-action-abandon")));
        expect(calls("/abandon-unconfirmed")).toHaveLength(0);
        expect(target.queryByTestId("native-action-abandon")).toBeNull();
      });
      it("同设备同窗失联仍能手动核对旧原号，并明确放弃且不恢复新写", async () => {
        const { mounted, target } = await listedPair();
        mounted.rerender(panel(true));
        expect(screen.queryByTestId("inbox-review-find")).toBeNull();
        expect(target.queryByTestId("native-action-abandon")).toBeNull();
        routes.verify = () => json(row);
        await act(async () => fireEvent.click(target.getByTestId("native-action-verify")));
        expect(calls("/act_lost/verify")).toHaveLength(1);
        await act(async () => fireEvent.click(target.getByTestId("native-action-abandon")));
        expect(calls("/act_lost/abandon-unconfirmed")).toHaveLength(1);
        expect(posts).toEqual([]);
      });
      it("换配对后不以旧原号继续核对或处置", async () => {
        const { target } = await listedPair();
        act(() => advancePairingEpoch());
        expect(target.queryByTestId("native-action-verify")).toBeNull();
        expect(target.queryByTestId("native-action-abandon")).toBeNull();
        expect(calls("/act_lost/verify")).toHaveLength(0);
        expect(calls("/act_lost/abandon-unconfirmed")).toHaveLength(0);
      });
      it.each(["本窗", "旧窗"])(
        "同项混合历史多号先放弃%s，最后一号收口才说明已放弃",
        async (first) => {
          const foreign = { ...row, actionId: "act_previous" };
          const elsewhere = { ...row, actionId: "act_elsewhere", operation: "retract" };
          const local = { ...row, operation: "retract" };
          routes.actionRows = [elsewhere, local];
          routes.review = () => json({ ...result, items: [foreign, row] });
          routes.readResponse = (id) => json({ ...row, actionId: id });
          await mount();
          await waitFor(() =>
            expect(screen.getAllByTestId("native-action-anchor")).toHaveLength(2)
          );
          fireEvent.click(find());
          const oldButton = await screen.findByTestId("inbox-review-abandon");
          const listed = within(screen.getAllByTestId("native-action-anchor")[1]);
          await listed.findByText(/队列第 1 项/);
          expect(readActionAnchors(session)).toEqual([]);
          const firstLocal = first === "本窗";
          const remaining = firstLocal ? foreign : row;
          if (firstLocal) routes.actionRows = [elsewhere];
          routes.review = () => json({ ...result, items: [remaining] });
          vi.mocked(window.confirm).mockReturnValueOnce(false);
          const firstButton = firstLocal ? listed.getByTestId("native-action-abandon") : oldButton;
          fireEvent.click(firstButton);
          expect(calls("/abandon-unconfirmed")).toHaveLength(0);
          await act(async () => fireEvent.click(firstButton));
          expect(
            calls(`/${firstLocal ? actionId : foreign.actionId}/abandon-unconfirmed`)
          ).toHaveLength(1);
          expect(screen.queryByText(/本设备已放弃等待/)).toBeNull();
          expect(screen.getByTestId("native-inbox-retract-blocked")).toHaveTextContent(
            /本设备有未决撤回/
          );
          expect(screen.queryByTestId("native-inbox-retract")).toBeNull();
          if (firstLocal) {
            expect(screen.getByTestId("native-action-anchor")).toHaveAttribute(
              "data-action-id",
              "act_elsewhere"
            );
            fireEvent.click(find());
            await screen.findByTestId("inbox-review-abandon");
          } else {
            expect(listed.getByText(/队列第 1 项/)).toBeVisible();
          }
          routes.inbox = [mixed];
          routes.viewRevision = 2;
          routes.actionRows = [elsewhere];
          fireEvent.click(
            firstLocal
              ? screen.getByTestId("inbox-review-abandon")
              : listed.getByTestId("native-action-abandon")
          );
          await screen.findByTestId("native-inbox-retract");
          expect(screen.getByText(/本设备已放弃等待/)).toBeVisible();
          expect(calls(`/${remaining.actionId}/abandon-unconfirmed`)).toHaveLength(1);
          expect(calls("/act_elsewhere/abandon-unconfirmed")).toHaveLength(0);
          expect(screen.getByTestId("native-action-anchor")).toHaveAttribute(
            "data-action-id",
            "act_elsewhere"
          );
          expect(posts).toEqual([]);
          expect(readActionAnchors(session)).toEqual([]);
        }
      );
    });
  });
});

it("原生核对用键盘展开收起，保留草稿，无请求，修订替换时收起", async () => {
  const user = userEvent.setup();
  const text = "相同的第一行" + "x".repeat(150) + "\n  <a href=x>原文</a>";
  const item = {
    id: "peek",
    text,
    delivery: "queue" as const,
    objectRevision: "old",
    attachmentCount: 0,
  };
  await renderInbox(item, [{ ...item, id: "file", text: "", attachmentCount: 1 }]);
  fireEvent.change(draftInput(), { target: { value: "本地草稿" } });
  const requests = vi.mocked(fetch).mock.calls.length;
  const button = screen.getByTestId("inbox-preview-peek").closest("button")!;
  expect(button).toHaveAttribute("type", "button");
  expect(button).toHaveAttribute("aria-expanded", "false");
  expect(screen.getByTestId("inbox-preview-file").closest("button")).toBeNull();
  button.focus();
  await user.keyboard("{Enter}");
  expect(button).toHaveAttribute("aria-expanded", "true");
  expect(screen.getByTestId("inbox-content-peek").textContent).toBe(text);
  expect(screen.getByTestId("inbox-content-peek").querySelector("a")).toBeNull();
  await user.keyboard(" ");
  expect(screen.queryByTestId("inbox-content-peek")).toBeNull();
  expect(button).toHaveFocus();
  fireEvent.click(button);
  expect(draftInput()).toHaveValue("本地草稿");
  expect(fetch).toHaveBeenCalledTimes(requests);
  expect(posts).toEqual([]);
  routes.inbox = [{ ...item, text: "替换后的内容", objectRevision: "new" }];
  routes.viewRevision = 2;
  act(() => MockEventSource.latest().emit("revision", "2"));
  await waitFor(() =>
    expect(screen.getByTestId("inbox-preview-peek")).toHaveTextContent("替换后的内容")
  );
  expect(screen.queryByTestId("inbox-content-peek")).toBeNull();
  expect(draftInput()).toHaveValue("本地草稿");
});

it("原窗失联后立刻撤下已展开的核对内容，旧快照没有展开入口", async () => {
  const mounted = await mountedWindow();
  fireEvent.click(screen.getByTestId("inbox-preview-msg_mixed"));
  expect(screen.getByTestId("inbox-content-msg_mixed").textContent).toBe(mixed.text);
  mounted.rerender(panel(true));
  expect(screen.queryByTestId("inbox-content-msg_mixed")).toBeNull();
  expect(screen.getByTestId("inbox-preview-msg_mixed").closest("button")).toBeNull();
  expect(posts).toEqual([]);
});

it("缺条目修订，同 ID 原生项目经 SSE 换文或被移除后重现，均需重新选择", async () => {
  const item = { id: "a", text: "旧内容", delivery: "queue" as const, attachmentCount: 0 };
  await renderInbox(item);
  const update = (revision: number, inbox: InboxView[]) => {
    routes.viewRevision = revision;
    routes.inbox = inbox;
    act(() => MockEventSource.latest().emit("revision", String(revision)));
  };
  fireEvent.click(screen.getByTestId("inbox-preview-a"));
  expect(screen.getByTestId("inbox-content-a")).toHaveTextContent("旧内容");
  update(2, [{ ...item, text: "新内容" }]);
  await waitFor(() => expect(screen.getByTestId("inbox-preview-a")).toHaveTextContent("新内容"));
  expect(screen.queryByTestId("inbox-content-a")).toBeNull();
  fireEvent.click(screen.getByTestId("inbox-preview-a"));
  update(3, []);
  await waitFor(() => expect(screen.queryByTestId("inbox-preview-a")).toBeNull());
  update(4, [item]);
  await screen.findByTestId("inbox-preview-a");
  expect(screen.queryByTestId("inbox-content-a")).toBeNull();
  expect(posts).toEqual([]);
});

it("同屏原生与本地即使同 ID 也只展开当前一项，保留草稿且零请求", async () => {
  routes.viewFields = { readCapabilities: { readActionList: true, readOutbox: true } };
  routes.outboxItems = [
    {
      actionId: "a",
      owner: "tuvis",
      state: "queued",
      attachmentCount: 0,
      textSummary: "本地",
      text: "本地全文",
    },
  ];
  const item = { id: "a", text: "原生 A", delivery: "queue" as const, attachmentCount: 0 };
  await renderInbox(item, [{ ...item, id: "b", text: "原生 B" }]);
  await screen.findByTestId("outbox-preview-a");
  fireEvent.change(draftInput(), { target: { value: "自己的草稿" } });
  const requests = vi.mocked(fetch).mock.calls.length;
  for (const [source, id] of [
    ["inbox", "a"],
    ["inbox", "b"],
    ["outbox", "a"],
    ["inbox", "a"],
  ]) {
    fireEvent.click(screen.getByTestId(source + "-preview-" + id));
    expect(screen.getByTestId(source + "-content-" + id)).toBeVisible();
    expect(screen.getAllByTestId(/^(inbox|outbox)-content-/)).toHaveLength(1);
  }
  fireEvent.click(screen.getByTestId("inbox-preview-a"));
  expect(screen.queryAllByTestId(/^(inbox|outbox)-content-/)).toHaveLength(0);
  expect(draftInput()).toHaveValue("自己的草稿");
  expect(posts).toEqual([]);
  expect(fetch).toHaveBeenCalledTimes(requests);
});
