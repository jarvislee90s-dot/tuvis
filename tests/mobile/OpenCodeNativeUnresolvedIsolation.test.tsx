import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import OpenCodeNativePanel from "@/mobile/OpenCodeNativePanel";
import {
  addActionAnchor,
  actionAnchorStorageKey,
  hasUnresolvedAction,
  rememberActionBinding,
  removeActionAnchor,
  resetActionAnchorMemoryForTests,
} from "@/mobile/opencodeActionAnchors";
import { MockEventSource } from "./eventSourceMock";
import { submitOpenCodeAction } from "@/mobile/opencodeNativeApi";

let session: string;
let nextSession = 0;
const binding = "binding-1";
let sendKey: string;
const response = (body: unknown) => new Response(JSON.stringify(body), { status: 200 });
let posts: Record<string, unknown>[];
let releases: Array<(value: Response) => void>;
let actionMode: "unknown" | "pending" | "confirmed";
let pendingItems: unknown[];
let outboxItems: unknown[];
let verifies: string[];

function installServer(runtimeState: "ready" | "running" = "ready") {
  vi.stubGlobal("EventSource", MockEventSource as unknown as typeof EventSource);
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.endsWith("/opencode/actions") && init?.method === "POST") {
        const body = JSON.parse(String(init.body)) as Record<string, unknown>;
        posts.push(body);
        if (actionMode === "confirmed")
          return response({ actionId: body.actionId, state: "confirmed" });
        if (actionMode === "pending")
          return new Promise<Response>((resolve) => releases.push(resolve));
        return response({ actionId: body.actionId, state: "unconfirmed" });
      }
      if (url.includes("/opencode/view"))
        return response({
          sessionId: session,
          bindingToken: binding,
          revision: 1,
          complete: true,
          capabilities: {
            send: { allowed: true, evidence: "prompt", reasonCode: null },
            set_agent: { allowed: true, evidence: "agent", reasonCode: null },
            stop_session: { allowed: true, evidence: "interrupt", reasonCode: null },
            answer_group: { allowed: true, evidence: "answer", reasonCode: null },
            permission_once: { allowed: true, evidence: "once", reasonCode: null },
            permission_reject: { allowed: true, evidence: "reject", reasonCode: null },
          },
          operationDecisions: {
            send: { compatibility: "supported", allowed: true, reasonCode: null },
            set_agent: { compatibility: "supported", allowed: true, reasonCode: null },
            stop_session: { compatibility: "supported", allowed: true, reasonCode: null },
            answer_group: { compatibility: "supported", allowed: true, reasonCode: null },
            permission_once: { compatibility: "supported", allowed: true, reasonCode: null },
            permission_reject: { compatibility: "supported", allowed: true, reasonCode: null },
          },
          readCapabilities: { readAgents: true, readOutbox: true },
          messages: [],
          pending: pendingItems,
          inbox: [],
          runtimeState,
          files: {},
          route: "opencode_native",
          routeReasonCode: null,
        });
      if (url.includes("/opencode/agents"))
        return response({
          current: "build",
          options: [
            { id: "build", name: "Build" },
            { id: "plan", name: "Plan" },
            { id: "other", name: "Other" },
          ],
        });
      if (url.includes("/opencode/outbox"))
        return response({ sessionId: session, revision: 0, paused: false, items: outboxItems });
      if (url.includes("/opencode/actions/")) {
        if (url.endsWith("/abandon-unconfirmed"))
          return response({
            actionId: url.split("/").at(-2),
            state: "unconfirmed",
            reasonCode: "user_abandoned",
          });
        if (url.endsWith("/verify")) verifies.push(url);
        return response({
          actionId: url.split("/").at(url.endsWith("/verify") ? -2 : -1),
          state: "unconfirmed",
        });
      }
      throw new Error(`Unexpected request: ${url}`);
    })
  );
}

beforeEach(() => {
  session = `isolation-session-${nextSession++}`;
  sendKey = `tuvis.opencodeNative.action.${session}`;
  resetActionAnchorMemoryForTests();
  sessionStorage.clear();
  MockEventSource.reset();
  posts = [];
  releases = [];
  actionMode = "unknown";
  pendingItems = [];
  outboxItems = [];
  verifies = [];
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  const ids = [
    ...posts.map((post) => String(post.actionId)),
    ...["answer", "decide", "stop"].flatMap((kind) => [`write-${kind}`, `read-${kind}`]),
    ...Array.from({ length: 21 }, (_, i) => `overflow-${i}`),
  ];
  for (const id of ids) removeActionAnchor(session, id);
  sessionStorage.clear();
  vi.unstubAllGlobals();
});

describe("同页未决动作隔离", () => {
  it.each(["answer", "decide", "stop"] as const)("storage 写入失败时 %s 锚不被接受", (kind) => {
    vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new DOMException("quota", "QuotaExceededError");
    });
    const id = `write-${kind}`;
    rememberActionBinding(id, binding);
    expect(addActionAnchor(session, { actionId: id, kind, targetId: "target" })).toBe(false);
    expect(hasUnresolvedAction(session, kind, "target", binding)).toBe(false);
  });

  it.each(["answer", "decide", "stop"] as const)("storage 读取失败后 %s 仍保持未决", (kind) => {
    const id = `read-${kind}`;
    rememberActionBinding(id, binding);
    addActionAnchor(session, { actionId: id, kind, targetId: "target" });
    vi.spyOn(Storage.prototype, "getItem").mockImplementation(() => {
      throw new DOMException("denied", "SecurityError");
    });
    expect(hasUnresolvedAction(session, kind, "target", binding)).toBe(true);
  });

  it.each([
    ["answer", "write"],
    ["decide", "write"],
    ["stop", "write"],
    ["answer", "read"],
    ["decide", "read"],
    ["stop", "read"],
  ] as const)("storage %s 在 %s 失败时重挂面板不能重发", async (kind, failure) => {
    pendingItems =
      kind === "answer"
        ? [
            {
              kind: "form",
              id: "form-ui",
              title: "表单",
              context_token: "ctx",
              state: "unknown",
              fields: [
                {
                  key: "q0",
                  title: "选择",
                  required: true,
                  kind: {
                    kind: "text",
                    custom: false,
                    options: [{ value: "yes", label: "同意" }],
                  },
                },
              ],
            },
          ]
        : kind === "decide"
          ? [
              {
                kind: "permission",
                id: "permission-ui",
                title: "授权",
                decisions: ["once", "reject"],
                context_token: "ctx",
              },
            ]
          : [];
    installServer(kind === "stop" ? "running" : "ready");
    const first = render(<OpenCodeNativePanel sessionId={session} />);
    const attempt = async () => {
      if (kind === "answer") {
        fireEvent.click((await screen.findAllByTestId("opencode-q-option"))[0]);
        fireEvent.click(screen.getByTestId("opencode-q-submit"));
      } else if (kind === "decide") {
        fireEvent.click((await screen.findAllByTestId("native-decision"))[0]);
      } else {
        fireEvent.click(await screen.findByTestId("native-stop"));
      }
    };
    await attempt();
    await waitFor(() => expect(posts).toHaveLength(1));
    const resultId =
      kind === "answer"
        ? "opencode-q-receipt"
        : kind === "decide"
          ? "native-decision-receipt"
          : "native-stop-result";
    await screen.findByTestId(resultId);
    if (failure === "read")
      vi.spyOn(Storage.prototype, "getItem").mockImplementation(() => {
        throw new DOMException("denied", "SecurityError");
      });
    else
      vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
        throw new DOMException("quota", "QuotaExceededError");
      });
    first.unmount();
    render(<OpenCodeNativePanel sessionId={session} />);
    if (kind === "decide") {
      const row = await screen.findByTestId("native-action-anchor");
      expect(row.dataset.actionId).toBe(String(posts[0].actionId));
      expect(row.querySelector('[data-testid="native-action-verify"]')).not.toBeNull();
      // R7（P1-4）：未决审批存在时，已兼容决定按钮置灰禁用（不再隐藏），无法重发。
      const decisions = screen.getAllByTestId("native-decision");
      expect(decisions.length).toBeGreaterThan(0);
      for (const btn of decisions) expect(btn).toBeDisabled();
      expect(hasUnresolvedAction(session, "decide", "permission-ui", binding)).toBe(true);
    } else if (kind === "stop") {
      await screen.findByTestId("native-messages-toggle");
      expect(hasUnresolvedAction(session, "stop", session, binding)).toBe(true);
      const stop = screen.queryByTestId("native-stop");
      if (stop) fireEvent.click(stop);
    } else {
      await attempt();
    }
    await act(async () => {
      await Promise.resolve();
    });
    expect(posts).toHaveLength(1);
  });

  it.each([false, true])(
    "r3_operation_evidence 答题未知后核对不重发，放弃解锁，刷新=%s",
    async (reload) => {
      pendingItems = [
        {
          kind: "form",
          id: "form-ui",
          title: "表单",
          context_token: "ctx",
          state: "unknown",
          fields: [
            {
              key: "q0",
              title: "选择",
              required: true,
              kind: { kind: "text", custom: false, options: [{ value: "yes", label: "同意" }] },
            },
          ],
        },
      ];
      installServer();
      const first = render(<OpenCodeNativePanel sessionId={session} />);
      fireEvent.click((await screen.findAllByTestId("opencode-q-option"))[0]);
      fireEvent.click(screen.getByTestId("opencode-q-submit"));
      expect(await screen.findByTestId("opencode-q-receipt")).toHaveAttribute(
        "data-kind",
        "unknown"
      );
      if (reload) {
        first.unmount();
        resetActionAnchorMemoryForTests();
        render(<OpenCodeNativePanel sessionId={session} />);
      }
      const row = await screen.findByTestId("native-action-anchor");
      fireEvent.click(within(row).getByTestId("native-action-verify"));
      await waitFor(() => expect(verifies).toHaveLength(1));
      expect(posts).toHaveLength(1);
      fireEvent.click(
        await screen.findByTestId(
          reload ? "native-action-dismiss-all" : "native-action-verify-dismiss"
        )
      );
      expect(screen.queryByTestId("native-action-verify-note")).toBeNull();
      expect(screen.getByTestId("native-action-verify")).toBeEnabled();
      expect(screen.getByTestId("native-action-unknown-disposition")).toBeVisible();
      expect(posts).toHaveLength(1);
      fireEvent.click(within(row).getByTestId("native-action-abandon"));
      await waitFor(() => expect(screen.queryByTestId("native-action-anchor")).toBeNull());
      if (reload) fireEvent.click((await screen.findAllByTestId("opencode-q-option"))[0]);
      const button = await screen.findByTestId("opencode-q-submit");
      expect(button).toBeEnabled();
      actionMode = "confirmed";
      fireEvent.click(button);
      expect(await screen.findByTestId("opencode-q-receipt")).toHaveAttribute(
        "data-kind",
        "confirmed"
      );
      expect(posts).toHaveLength(2);
      expect(posts[0].actionId).not.toEqual(posts[1].actionId);
    }
  );

  it("超过 20 个未决锚后最早动作仍禁止重发", () => {
    for (let i = 0; i < 21; i++) {
      const id = `overflow-${i}`;
      rememberActionBinding(id, binding);
      addActionAnchor(session, { actionId: id, kind: "answer", targetId: `form-${i}` });
    }
    expect(hasUnresolvedAction(session, "answer", "form-0", binding)).toBe(true);
  });

  it("set_agent 结果未知后禁止切换到另一模式", async () => {
    installServer();
    render(<OpenCodeNativePanel sessionId={session} />);
    const select = await screen.findByTestId("native-mode-select");
    fireEvent.change(select, { target: { value: "plan" } });
    fireEvent.click(screen.getByTestId("native-mode-switch"));
    await waitFor(() => expect(posts).toHaveLength(1));
    await screen.findByTestId("native-mode-error");
    fireEvent.change(select, { target: { value: "other" } });
    fireEvent.click(screen.getByTestId("native-mode-switch"));
    await act(async () => {
      await Promise.resolve();
    });
    expect(posts).toHaveLength(1);
  });

  it("set_agent 同步连点只派发一次", async () => {
    installServer();
    actionMode = "pending";
    render(<OpenCodeNativePanel sessionId={session} />);
    const select = await screen.findByTestId("native-mode-select");
    fireEvent.change(select, { target: { value: "plan" } });
    const button = screen.getByTestId("native-mode-switch");
    act(() => {
      button.click();
      button.click();
    });
    expect(posts).toHaveLength(1);
  });

  it("发送锚持久化后读取失败重挂仍锁定原动作并保留锚", async () => {
    installServer();
    actionMode = "pending";
    const first = render(<OpenCodeNativePanel sessionId={session} />);
    fireEvent.change(await screen.findByTestId("native-input"), { target: { value: "消息" } });
    fireEvent.click(screen.getByTestId("native-send"));
    await waitFor(() => expect(posts).toHaveLength(1));
    const actionId = String(posts[0].actionId);
    expect(sessionStorage.getItem(sendKey)).toBe(actionId);
    first.unmount();

    const originalGet = Storage.prototype.getItem;
    const get = vi.spyOn(Storage.prototype, "getItem").mockImplementation(function (
      this: Storage,
      key
    ) {
      if (key === sendKey) throw new DOMException("denied", "SecurityError");
      return originalGet.call(this, key);
    });
    const remove = vi.spyOn(Storage.prototype, "removeItem");
    const second = render(<OpenCodeNativePanel sessionId={session} />);
    await screen.findByTestId("native-messages-toggle");
    expect(await screen.findByTestId("native-verify")).toBeEnabled();
    fireEvent.change(screen.getByTestId("native-input"), { target: { value: "另一条消息" } });
    fireEvent.click(screen.getByTestId("native-send"));
    await act(async () => {
      await Promise.resolve();
    });
    expect(posts).toHaveLength(1);
    expect(remove).not.toHaveBeenCalledWith(sendKey);
    get.mockRestore();
    expect(sessionStorage.getItem(sendKey)).toBe(actionId);
    second.unmount();
    render(<OpenCodeNativePanel sessionId={session} />);
    expect(await screen.findByTestId("native-verify")).toBeEnabled();
    expect(sessionStorage.getItem(sendKey)).toBe(actionId);
    expect(posts).toHaveLength(1);
  });

  it.each(["retract", "mode"] as const)(
    "发送结果未知时 %s 锚写入失败保留原回执并在操作附近提示",
    async (operation) => {
      outboxItems = [
        {
          actionId: "queued-item",
          owner: "tuvis",
          state: "queued",
          reasonCode: "OC_BINDING_STALE",
          textSummary: "待发消息",
          attachmentCount: 0,
        },
      ];
      installServer();
      vi.spyOn(window, "confirm").mockReturnValue(true);
      render(<OpenCodeNativePanel sessionId={session} />);
      fireEvent.change(await screen.findByTestId("native-input"), {
        target: { value: "发送消息" },
      });
      fireEvent.click(screen.getByTestId("native-send"));
      await waitFor(() => expect(posts).toHaveLength(1));
      const originalId = String(posts[0].actionId);
      await screen.findByTestId("native-receipt-unconfirmed");
      const setItem = Storage.prototype.setItem;
      const failedKey =
        operation === "mode"
          ? actionAnchorStorageKey(session)
          : `tuvis.opencodeNative.outboxControl.${session}`;
      const failedWrites: string[] = [];
      vi.spyOn(Storage.prototype, "setItem").mockImplementation(function (
        this: Storage,
        key,
        value
      ) {
        if (key === failedKey || key === `${failedKey}.ids`) {
          failedWrites.push(key);
          throw new DOMException("quota exceeded", "QuotaExceededError");
        }
        return setItem.call(this, key, value);
      });
      let area: HTMLElement;
      if (operation === "mode") {
        fireEvent.change(await screen.findByTestId("native-mode-select"), {
          target: { value: "plan" },
        });
        area = screen.getByTestId("native-mode").parentElement!;
        fireEvent.click(screen.getByTestId("native-mode-switch"));
      } else {
        area = await screen.findByTestId("native-outbox");
        const button = await screen.findByTestId(`outbox-${operation}-queued-item`);
        expect(button).toBeEnabled();
        fireEvent.click(button);
      }
      await waitFor(() => expect(failedWrites.length).toBeGreaterThan(0));
      expect.soft(posts).toHaveLength(1);
      expect.soft(sessionStorage.getItem(sendKey)).toBe(originalId);
      expect.soft(screen.queryByTestId("native-receipt-unconfirmed")).toBeVisible();
      const verify = screen.getByTestId("native-verify");
      expect(verify).toBeEnabled();
      fireEvent.click(verify);
      await waitFor(() =>
        expect(verifies.some((url) => url.endsWith(`/actions/${originalId}/verify`))).toBe(true)
      );
      const notice =
        operation === "mode"
          ? within(area).queryByTestId("native-mode-error")
          : within(area).queryByText(
              /无法保存|存储.*失败|storage.*(unavailable|failed)|unable to (save|store)/i
            );
      expect(notice).toBeVisible();
    }
  );

  it("发送结果未知时 prioritize 置灰并给出可见原因，API 能力隔离仍保留", async () => {
    outboxItems = [
      {
        actionId: "queued-item",
        owner: "tuvis",
        state: "queued",
        reasonCode: "OC_BINDING_STALE",
        textSummary: "待发消息",
        attachmentCount: 0,
      },
    ];
    installServer();
    render(<OpenCodeNativePanel sessionId={session} />);
    const outbox = await screen.findByTestId("native-outbox");
    const prioritizeBtn = within(outbox).queryByTestId("outbox-prioritize-queued-item");
    if (prioritizeBtn !== null) {
      expect(prioritizeBtn).toBeDisabled();
      expect(prioritizeBtn.getAttribute("aria-describedby")).toBeTruthy();
    }
    // retract 仍是真实入口（同场隔离行为不因插队状态改变）。
    expect(within(outbox).getByTestId("outbox-retract-queued-item")).toBeEnabled();
    // API 能力保留：提交走既有唯一写入口，operation 仅携带目标 id。
    await expect(
      submitOpenCodeAction({
        actionId: "act-prioritize-capability",
        sessionId: session,
        bindingToken: binding,
        operation: { kind: "prioritize_outbox", targetActionId: "queued-item" },
      })
    ).resolves.toMatchObject({ actionId: "act-prioritize-capability" });
    await waitFor(() => expect(posts).toHaveLength(1));
    expect(posts[0].operation).toEqual({
      kind: "prioritize_outbox",
      targetActionId: "queued-item",
    });
    expect(posts[0]).not.toHaveProperty("text");
  });

  it("旧面板卸载后的发送回执不能删除新动作锚", async () => {
    installServer();
    actionMode = "pending";
    const oldPanel = render(<OpenCodeNativePanel sessionId={session} />);
    const input = await screen.findByTestId("native-input");
    fireEvent.change(input, { target: { value: "旧消息" } });
    fireEvent.click(screen.getByTestId("native-send"));
    await waitFor(() => expect(posts).toHaveLength(1));
    oldPanel.unmount();
    // 通过恢复面板显式放弃旧锚，同时清理 storage 和同页内存副本。
    const recovery = render(<OpenCodeNativePanel sessionId={session} />);
    fireEvent.click(await screen.findByTestId("native-abandon"));
    await screen.findByTestId("native-receipt-abandoned");
    recovery.unmount();
    render(<OpenCodeNativePanel sessionId={session} />);
    const newInput = await screen.findByTestId("native-input");
    fireEvent.change(newInput, { target: { value: "新消息" } });
    fireEvent.click(screen.getByTestId("native-send"));
    await waitFor(() => expect(posts).toHaveLength(2));
    const newId = String(posts[1].actionId);
    expect(sessionStorage.getItem(sendKey)).toBe(newId);
    await act(async () => {
      releases[0](response({ actionId: posts[0].actionId, state: "confirmed" }));
    });
    expect(sessionStorage.getItem(sendKey)).toBe(newId);
  });

  it("set_agent 收到 not_sent(reason=null) 后跨刷新可见原因与就地核对/放弃出口，点核对收敛后可再次切换成功", async () => {
    let firstPost = true;
    let actionList: unknown[] = [];
    vi.stubGlobal("EventSource", MockEventSource as unknown as typeof EventSource);
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        if (url.endsWith("/opencode/actions") && init?.method === "POST") {
          const body = JSON.parse(String(init.body)) as Record<string, unknown>;
          posts.push(body);
          if (firstPost) {
            firstPost = false;
            return response({ actionId: body.actionId, state: "not_sent", reasonCode: null });
          }
          return response({
            actionId: body.actionId,
            state: "settled",
            reasonCode: "agent_switched",
          });
        }
        if (url.includes("/opencode/view"))
          return response({
            sessionId: session,
            bindingToken: binding,
            revision: 1,
            complete: true,
            capabilities: {
              send: { allowed: true, evidence: "prompt", reasonCode: null },
              set_agent: { allowed: true, evidence: "agent", reasonCode: null },
              stop_session: { allowed: true, evidence: "interrupt", reasonCode: null },
              answer_group: { allowed: true, evidence: "answer", reasonCode: null },
              permission_once: { allowed: true, evidence: "once", reasonCode: null },
              permission_reject: { allowed: true, evidence: "reject", reasonCode: null },
            },
            operationDecisions: {
              send: { compatibility: "supported", allowed: true, reasonCode: null },
              set_agent: { compatibility: "supported", allowed: true, reasonCode: null },
              stop_session: { compatibility: "supported", allowed: true, reasonCode: null },
              answer_group: { compatibility: "supported", allowed: true, reasonCode: null },
              permission_once: { compatibility: "supported", allowed: true, reasonCode: null },
              permission_reject: { compatibility: "supported", allowed: true, reasonCode: null },
            },
            readCapabilities: { readAgents: true, readOutbox: true, readActionList: true },
            messages: [],
            pending: [],
            inbox: [],
            runtimeState: "ready",
            files: {},
            route: "opencode_native",
            routeReasonCode: null,
          });
        if (url.includes("/opencode/agents"))
          return response({
            current: "plan",
            options: [
              { id: "build", name: "Build" },
              { id: "plan", name: "Plan" },
            ],
          });
        if (url.includes("/opencode/outbox"))
          return response({ sessionId: session, revision: 0, paused: false, items: [] });
        if (url.includes("/opencode/actions?") && (!init?.method || init.method === "GET"))
          return response(actionList);
        if (url.endsWith("/verify")) {
          verifies.push(url);
          const id = url.split("/").slice(-2, -1)[0];
          return response({ actionId: id, state: "not_sent", reasonCode: "precheck_failed" });
        }
        throw new Error(`Unexpected request: ${url}`);
      })
    );

    const first = render(<OpenCodeNativePanel sessionId={session} />);
    fireEvent.change(await screen.findByTestId("native-mode-select"), {
      target: { value: "build" },
    });
    fireEvent.click(screen.getByTestId("native-mode-switch"));
    await waitFor(() => expect(posts).toHaveLength(1));
    const actionId = String(posts[0].actionId);
    actionList = [{ actionId, state: "not_sent", operation: "set_agent", reasonCode: null }];
    // 模拟 F5 刷新：卸载组件、清空内存、保留 sessionStorage
    first.unmount();
    resetActionAnchorMemoryForTests();

    const origShowModal = HTMLDialogElement.prototype.showModal;
    HTMLDialogElement.prototype.showModal = function () {
      this.setAttribute("open", "");
    };
    try {
      render(<OpenCodeNativePanel sessionId={session} />);
      const trigger = await screen.findByTestId("native-session-options-trigger");
      fireEvent.click(trigger);
      const blocked = await screen.findByTestId("native-mode-switch-blocked");
      expect(blocked).toBeVisible();
      expect(screen.getByTestId("native-mode-switch")).toBeDisabled();
      fireEvent.click(screen.getByTestId("native-mode-blocked-verify"));
      await waitFor(() => expect(verifies).toHaveLength(1));
      actionList = [];
      await waitFor(() =>
        expect(screen.queryByTestId("native-mode-switch-blocked")).not.toBeInTheDocument()
      );
      fireEvent.change(screen.getByTestId("native-mode-select"), { target: { value: "build" } });
      const switchBtn = screen.getByTestId("native-mode-switch");
      expect(switchBtn).toBeEnabled();
      fireEvent.click(switchBtn);
      await waitFor(() => expect(posts).toHaveLength(2));
    } finally {
      HTMLDialogElement.prototype.showModal = origShowModal;
    }
  });

  it("set_agent 收到 503 无账本 404 后跨刷新点放弃本次核对清锚解灰，并可再次切换成功", async () => {
    let firstPost = true;
    const abandons: string[] = [];
    vi.stubGlobal("EventSource", MockEventSource as unknown as typeof EventSource);
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        if (url.endsWith("/opencode/actions") && init?.method === "POST") {
          const body = JSON.parse(String(init.body)) as Record<string, unknown>;
          posts.push(body);
          if (firstPost) {
            firstPost = false;
            return new Response(JSON.stringify({ reasonCode: "OC_READ_BUSY" }), { status: 503 });
          }
          return response({
            actionId: body.actionId,
            state: "settled",
            reasonCode: "agent_switched",
          });
        }
        if (url.includes("/opencode/view"))
          return response({
            sessionId: session,
            bindingToken: binding,
            revision: 1,
            complete: true,
            capabilities: {
              send: { allowed: true, evidence: "prompt", reasonCode: null },
              set_agent: { allowed: true, evidence: "agent", reasonCode: null },
              stop_session: { allowed: true, evidence: "interrupt", reasonCode: null },
              answer_group: { allowed: true, evidence: "answer", reasonCode: null },
              permission_once: { allowed: true, evidence: "once", reasonCode: null },
              permission_reject: { allowed: true, evidence: "reject", reasonCode: null },
            },
            operationDecisions: {
              send: { compatibility: "supported", allowed: true, reasonCode: null },
              set_agent: { compatibility: "supported", allowed: true, reasonCode: null },
              stop_session: { compatibility: "supported", allowed: true, reasonCode: null },
              answer_group: { compatibility: "supported", allowed: true, reasonCode: null },
              permission_once: { compatibility: "supported", allowed: true, reasonCode: null },
              permission_reject: { compatibility: "supported", allowed: true, reasonCode: null },
            },
            readCapabilities: { readAgents: true, readOutbox: true, readActionList: true },
            messages: [],
            pending: [],
            inbox: [],
            runtimeState: "ready",
            files: {},
            route: "opencode_native",
            routeReasonCode: null,
          });
        if (url.includes("/opencode/agents"))
          return response({
            current: "plan",
            options: [
              { id: "build", name: "Build" },
              { id: "plan", name: "Plan" },
            ],
          });
        if (url.includes("/opencode/outbox"))
          return response({ sessionId: session, revision: 0, paused: false, items: [] });
        if (url.includes("/opencode/actions?") && (!init?.method || init.method === "GET"))
          return response([]);
        if (url.endsWith("/abandon-unconfirmed")) {
          abandons.push(url);
          return new Response(JSON.stringify({ reasonCode: "OC_ACTION_NOT_FOUND" }), {
            status: 404,
          });
        }
        throw new Error(`Unexpected request: ${url}`);
      })
    );

    const first = render(<OpenCodeNativePanel sessionId={session} />);
    fireEvent.change(await screen.findByTestId("native-mode-select"), {
      target: { value: "build" },
    });
    fireEvent.click(screen.getByTestId("native-mode-switch"));
    await waitFor(() => expect(posts).toHaveLength(1));
    // 模拟 F5 刷新：卸载组件、清空内存、保留 sessionStorage
    first.unmount();
    resetActionAnchorMemoryForTests();

    render(<OpenCodeNativePanel sessionId={session} />);
    await screen.findByTestId("native-mode-switch-blocked");
    fireEvent.click(screen.getByTestId("native-mode-blocked-abandon"));
    await waitFor(() => expect(abandons).toHaveLength(1));
    await waitFor(() =>
      expect(screen.queryByTestId("native-mode-switch-blocked")).not.toBeInTheDocument()
    );
    fireEvent.change(screen.getByTestId("native-mode-select"), { target: { value: "build" } });
    const switchBtn = screen.getByTestId("native-mode-switch");
    expect(switchBtn).toBeEnabled();
    fireEvent.click(switchBtn);
    await waitFor(() => expect(posts).toHaveLength(2));
  });

  it("syncActionAnchors 收到终态 not_sent(precheck_failed) 后同步清 sessionStorage 锚且切换模式立即可点", async () => {
    const orphanId = "act_sync_tombstoned";
    addActionAnchor(session, { actionId: orphanId, kind: "set_agent", targetId: "build" });
    rememberActionBinding(orphanId, binding);
    expect(hasUnresolvedAction(session, "set_agent", session, binding)).toBe(true);

    vi.stubGlobal("EventSource", MockEventSource as unknown as typeof EventSource);
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        if (url.includes("/opencode/view"))
          return response({
            sessionId: session,
            bindingToken: binding,
            revision: 1,
            complete: true,
            capabilities: {
              send: { allowed: true, evidence: "prompt", reasonCode: null },
              set_agent: { allowed: true, evidence: "agent", reasonCode: null },
              stop_session: { allowed: true, evidence: "interrupt", reasonCode: null },
              answer_group: { allowed: true, evidence: "answer", reasonCode: null },
              permission_once: { allowed: true, evidence: "once", reasonCode: null },
              permission_reject: { allowed: true, evidence: "reject", reasonCode: null },
            },
            operationDecisions: {
              send: { compatibility: "supported", allowed: true, reasonCode: null },
              set_agent: { compatibility: "supported", allowed: true, reasonCode: null },
              stop_session: { compatibility: "supported", allowed: true, reasonCode: null },
              answer_group: { compatibility: "supported", allowed: true, reasonCode: null },
              permission_once: { compatibility: "supported", allowed: true, reasonCode: null },
              permission_reject: { compatibility: "supported", allowed: true, reasonCode: null },
            },
            readCapabilities: { readAgents: true, readOutbox: true, readActionList: true },
            messages: [],
            pending: [],
            inbox: [],
            runtimeState: "ready",
            files: {},
            route: "opencode_native",
            routeReasonCode: null,
          });
        if (url.includes("/opencode/agents"))
          return response({
            current: "plan",
            options: [
              { id: "build", name: "Build" },
              { id: "plan", name: "Plan" },
            ],
          });
        if (url.includes("/opencode/outbox"))
          return response({ sessionId: session, revision: 0, paused: false, items: [] });
        if (url.includes("/opencode/actions?") && (!init?.method || init.method === "GET"))
          return response([
            {
              actionId: orphanId,
              state: "not_sent",
              operation: "set_agent",
              reasonCode: "precheck_failed",
            },
          ]);
        throw new Error(`Unexpected request: ${url}`);
      })
    );

    render(<OpenCodeNativePanel sessionId={session} />);
    await waitFor(() =>
      expect(hasUnresolvedAction(session, "set_agent", session, binding)).toBe(false)
    );
    fireEvent.change(await screen.findByTestId("native-mode-select"), {
      target: { value: "build" },
    });
    expect(screen.getByTestId("native-mode-switch")).toBeEnabled();
  });

  it("D25：不在 view.inbox 的活代际 acknowledged 行可见，放弃本次核对后清锚消失", async () => {
    const ackId = "ack-absent-live";
    let listRows: Array<Record<string, unknown>> = [
      {
        actionId: ackId,
        operation: "send",
        state: "acknowledged",
        nativeId: `msg_${ackId}`,
        runtimeDead: false,
      },
    ];
    const abandonCalls: string[] = [];
    vi.stubGlobal("EventSource", MockEventSource as unknown as typeof EventSource);
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        if (init?.method === "POST" && url.endsWith(`/${ackId}/abandon-unconfirmed`)) {
          abandonCalls.push(url);
          listRows = listRows.map((row) => ({ ...row, reasonCode: "user_abandoned" }));
          return response({
            actionId: ackId,
            state: "acknowledged",
            nativeId: `msg_${ackId}`,
            reasonCode: "user_abandoned",
          });
        }
        if (url.includes("/opencode/view"))
          return response({
            sessionId: session,
            bindingToken: binding,
            revision: 1,
            complete: true,
            capabilities: {
              send: { allowed: true, evidence: "prompt", reasonCode: null },
            },
            operationDecisions: {
              send: { compatibility: "supported", allowed: true, reasonCode: null },
            },
            readCapabilities: { readAgents: true, readOutbox: true, readActionList: true },
            messages: [],
            pending: [],
            inbox: [],
            runtimeState: "ready",
            files: {},
            route: "opencode_native",
            routeReasonCode: null,
          });
        if (url.includes("/opencode/agents"))
          return response({
            current: "build",
            options: [{ id: "build", name: "Build" }],
          });
        if (url.includes("/opencode/outbox"))
          return response({ sessionId: session, revision: 0, paused: false, items: [] });
        if (url.includes("/opencode/actions?") && (!init?.method || init.method === "GET"))
          return response(listRows);
        throw new Error(`Unexpected request: ${url}`);
      })
    );

    render(<OpenCodeNativePanel sessionId={session} />);
    const row = await screen.findByTestId("native-action-anchor");
    expect(row.dataset.actionId).toBe(ackId);
    fireEvent.click(within(row).getByTestId("native-action-abandon"));
    await waitFor(() => expect(abandonCalls).toHaveLength(1));
    await waitFor(() => expect(screen.queryByTestId("native-action-anchor")).toBeNull());
    expect(JSON.parse(sessionStorage.getItem(actionAnchorStorageKey(session)) ?? "[]")).toEqual([]);
  });
});
