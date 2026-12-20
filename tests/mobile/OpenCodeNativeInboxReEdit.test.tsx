// 2026-12-08 队列行对齐 Codex（上游 inbox）：位次/预览/字数、steer 不给插队、
// 「重新编辑」的防覆盖 → 撤回 → 有界核对 → 仅在 settled+inbox_cancelled 时回填。
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import OpenCodeNativePanel from "@/mobile/OpenCodeNativePanel";
import { resetActionAnchorMemoryForTests } from "@/mobile/opencodeActionAnchors";
import type { ActionView, InboxView } from "@/mobile/opencodeNativeApi";
import i18n from "@/i18n";
import { MockEventSource } from "./eventSourceMock";
import { pinZhNavigator } from "./pinZhNavigator";

let unpin: () => void;
beforeAll(async () => {
  unpin = await pinZhNavigator();
});
afterAll(() => unpin());

const session = "sess-inbox-reedit";
const binding = "bind-inbox";
const json = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status });

type Routes = {
  inbox?: InboxView[];
  retract?: ActionView;
  retractStatus?: number;
  retractHang?: boolean;
  /** GET /opencode/actions/{id}（有界核对） */
  actionRead?: ActionView;
  afterRetractInbox?: InboxView[];
  viewRevision?: number;
  capabilityRevision?: string;
  bindingToken?: string;
};

let routes: Routes;
let posts: string[];
let postBodies: Array<Record<string, unknown>>;
let postHeaders: Headers[];
let retractStarted: (() => void) | null;
let releaseRetract: ((response: Response) => void) | null;

function installServer() {
  vi.stubGlobal("EventSource", MockEventSource as unknown as typeof EventSource);
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (init?.method === "POST" && url.endsWith("/opencode/actions")) {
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
          routes.retract ?? {
            actionId: String(body.actionId),
            state: "settled",
            reasonCode: "inbox_cancelled",
          }
        );
      }
      if (init?.method && init.method !== "GET") throw new Error(`Unexpected write: ${url}`);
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
            promote_inbox: { allowed: true, evidence: "patch", reasonCode: null },
          },
          operationDecisions: {
            send: { compatibility: "supported", allowed: true, reasonCode: null },
            retract: { compatibility: "supported", allowed: true, reasonCode: null },
            promote_inbox: { compatibility: "hidden", allowed: false, reasonCode: null },
          },
          readCapabilities: { readActionList: true },
          messages: [],
          pending: [],
          inbox: routes.inbox ?? [],
          runtimeState: "ready",
          files: {},
          route: "opencode_native",
          routeReasonCode: null,
        });
      if (url.includes("/opencode/agents")) return json({ current: "build", options: [] });
      if (url.includes("/opencode/outbox"))
        return json({ sessionId: session, revision: 0, paused: false, items: [] });
      if (url.includes("/opencode/actions?")) return json([]);
      if (url.includes("/opencode/actions/"))
        return json(routes.actionRead ?? { actionId: "x", state: "unconfirmed" });
      throw new Error(`Unexpected request: ${url}`);
    })
  );
}

beforeEach(() => {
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
    await renderInbox({ id: "msg_q", text: "排队的第一行\n第二行不显示", delivery: "queue" }, [
      { id: "msg_s", text: "打断的那条", delivery: "steer" },
    ]);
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
});

describe("inbox 重新编辑", () => {
  it("撤回确定为 settled+inbox_cancelled：透传对象修订并回填原正文到输入框", async () => {
    await renderInbox({
      id: "msg_edit",
      text: "要改的原正文",
      delivery: "queue",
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
    await renderInbox({ id: "msg_edit", text: "原正文", delivery: "queue" });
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
    routes.inbox = [{ id: "msg_win_switch", text: "窗口A的正文", delivery: "queue" }];
    installServer();
    const { rerender } = render(
      <OpenCodeNativePanel sessionId={session} windowIdentity="win-a" />
    );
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
    await renderInbox({ id: "msg_gone", text: "已被投递的正文", delivery: "queue" });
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
    await renderInbox({ id: "msg_lost", text: "结果未知的正文", delivery: "queue" });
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
