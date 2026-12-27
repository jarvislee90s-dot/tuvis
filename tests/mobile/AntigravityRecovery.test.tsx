import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import AntigravityDetail from "@/mobile/AntigravityDetail";
import type { ControlView } from "@/mobile/antigravity/api";
import { clearAgyMarkers, prefix, recall, remember } from "@/mobile/antigravity/markers";
import { clearDrafts } from "@/mobile/antigravity/drafts";
import { clearPendingDrafts, writePendingSlot } from "@/mobile/antigravity/pendingDrafts";
import { currentPairingEpoch } from "@/mobile/pairing-epoch";
import type { Session } from "@/types/session";
import { pinZhNavigator } from "./pinZhNavigator";

let unpin: () => void;
beforeAll(async () => {
  unpin = await pinZhNavigator();
});
afterAll(() => unpin());
afterEach(() => {
  cleanup();
  clearAgyMarkers();
  clearDrafts();
  clearPendingDrafts();
  sessionStorage.clear();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

const hostId = "host";
const sessionId = "sid";
const originalViewId = "v-orig";
const oldActionId = "11111111-2222-4333-8444-555555555555";
const pendingKey = prefix + JSON.stringify([hostId, sessionId, "cli", "send", originalViewId]);

const cliSession = {
  id: sessionId,
  agentType: "antigravity",
  form: "cli",
  status: "idle",
  pid: 1,
  projectPath: "/tmp",
} as Session;

function renderDetail(extraProps: Record<string, unknown> = {}) {
  return (
    <AntigravityDetail
      session={cliSession}
      expectedHostId={hostId}
      onBack={() => {}}
      {...extraProps}
    />
  );
}

function declaration(overrides: Record<string, unknown> = {}) {
  return {
    hostId,
    sessionId,
    form: "cli",
    phase: "unknown",
    allowed: [],
    reason: "antigravity_read_only",
    ...overrides,
  };
}

function readableBody(messages: unknown[], control: unknown = declaration()) {
  return Response.json({
    hostId,
    antigravity: {
      sessionId,
      form: "cli",
      reason: "recorded",
      pending: false,
      capabilities: { read: true },
      control,
    },
    messages,
    truncated: false,
  });
}

function writableControlView(overrides: Partial<ControlView> = {}): ControlView {
  return {
    viewId: originalViewId,
    hostId,
    sessionId,
    form: "cli",
    binding: "tok",
    phase: "idle",
    allowed: ["send"],
    ...overrides,
  };
}

function agyDeferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

describe("AG-P4-R3 详情层恢复实例稳定与写控件屏蔽", () => {
  it("agy_r3_detail_recovery_keeps_latched_and_inflight_get_unaborted_when_view_revalidation_returns_writable", async () => {
    // 预置原动作 pending 标记；正文首次不可读（no_transcript）→ 立即进入恢复并发起挂载自动核对。
    remember(pendingKey, oldActionId);
    const autoGet = agyDeferred<Response>();
    const manualGet = agyDeferred<Response>();
    const getSignals: AbortSignal[] = [];
    let receiptCalls = 0;
    let viewCalls = 0;
    let bodyReadable = false;
    const sentPosts: Array<{ actionId: string; text: string }> = [];

    vi.stubGlobal("fetch", async (path: string, init?: RequestInit) => {
      const url = String(path);
      if (url.includes("/channel")) return Response.json({ via: "lan", limited: false });
      if (url.includes("/session-messages")) {
        if (!bodyReadable) {
          return Response.json({
            hostId,
            antigravity: {
              sessionId,
              form: "cli",
              reason: "no_transcript",
              pending: false,
              capabilities: { read: false },
              control: declaration(),
            },
            messages: [],
            truncated: false,
          });
        }
        return readableBody(
          [{ seq: 1, role: "user", kind: "user", content: "recovered body" }],
          declaration()
        );
      }
      if (url.includes("/antigravity/view?")) {
        viewCalls += 1;
        if (viewCalls === 1) return new Response(null, { status: 500 });
        return Response.json(writableControlView());
      }
      if (url.includes("/antigravity/receipt?")) {
        receiptCalls += 1;
        const signal = init?.signal as AbortSignal;
        getSignals.push(signal);
        return receiptCalls === 1 ? autoGet.promise : manualGet.promise;
      }
      if (url.endsWith("/antigravity/actions")) {
        const body = JSON.parse(String(init?.body));
        sentPosts.push({ actionId: body.actionId, text: body.text });
        return Response.json({ hostId, sessionId, actionId: body.actionId, state: "unknown" });
      }
      throw new Error("unexpected fetch " + url);
    });

    render(renderDetail());
    // 进入恢复态：有恢复栏（核对在途时「核对送达」暂时隐藏，但「未观察到」或核对按钮区在），无草稿 textarea。
    await screen.findByText("未找到此会话的正文记录。");
    await waitFor(() => expect(getSignals.length).toBe(1));
    expect(screen.queryByRole("textbox")).toBeNull();

    // 在自动核对 GET 在途时让正文恢复可读 + 控制视图重验返回有效可写视图（allowed:["send"], binding:"tok"）。
    bodyReadable = true;
    await act(async () => {
      fireEvent.focus(window);
    });
    // 等待新一轮正文请求完成（页面消息出现或视图重验已发出）。
    await act(async () => {});
    // 核对在途请求不得因恢复重验而 abort。
    expect(getSignals[0].aborted).toBe(false);

    // 先结算自动核对为未人工核销的 unknown，再手动点「核对送达」发起一次可控 GET，在途时再触发 focus 重验。
    await act(async () => {
      autoGet.resolve(
        Response.json({ hostId, sessionId, actionId: oldActionId, state: "unknown" })
      );
    });
    const manualCheckBtn = await screen.findByRole("button", { name: "核对送达" });
    await waitFor(() => expect(manualCheckBtn).toBeEnabled());
    fireEvent.click(manualCheckBtn);
    await waitFor(() => expect(getSignals.length).toBe(2));
    const manualSignal = getSignals[1];
    expect(manualSignal.aborted).toBe(false);

    // 核对在途时重验（focus）返回可写视图：signal 仍不 abort，且恢复态维持（仅本地草稿）。
    await act(async () => {
      fireEvent.focus(window);
    });
    await act(async () => {});
    expect(manualSignal.aborted).toBe(false);
    await waitFor(() => {
      // 核对在途时恢复栏仍在（未观察到按钮在 loading 期间禁用展示），原标记未清除。
      expect(screen.getByTestId("agy-confirm-not-observed")).toBeVisible();
      expect(recall(pendingKey)).toBe(oldActionId);
      expect(screen.getByRole("textbox", { name: "消息草稿" })).toBeEnabled();
      expect(screen.getByRole("button", { name: "发送" })).toBeDisabled();
    });

    // 原动作核销（GET observed + manualConfirmed:true）→ 标记清除后退出恢复，正文可读且出现可写 textarea / 发送按钮。
    await act(async () => {
      manualGet.resolve(
        Response.json({
          hostId,
          sessionId,
          actionId: oldActionId,
          state: "observed",
          manualConfirmed: true,
        })
      );
    });
    await waitFor(() => expect(recall(pendingKey)).toBeUndefined());
    await waitFor(() => expect(screen.queryByTestId("agy-send-unavailable")).toBeNull());
    const box = await screen.findByRole("textbox", undefined, { timeout: 5000 });
    await screen.findByRole("button", { name: "发送" });
    fireEvent.change(box, { target: { value: "fresh next message" } });
    fireEvent.click(screen.getByRole("button", { name: "发送" }));
    await waitFor(() => expect(sentPosts).toHaveLength(1));
    expect(sentPosts[0].text).toBe("fresh next message");
    expect(sentPosts[0].actionId).not.toBe(oldActionId);
    expect(sentPosts[0].actionId).toMatch(
      /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i
    );
  });

  it("agy_r3_detail_after_settlement_recovers_writable_and_sends_next_message_with_new_action_id", async () => {
    // 正文可读但控制视图读取失败（/antigravity/view 首次 500）→ 进入 recoveryEnabled。
    remember(pendingKey, oldActionId);
    let viewCalls = 0;
    let bodyCalls = 0;
    const sentPosts: Array<{ actionId: string; text: string }> = [];
    let receiptMode: "unknown" | "manualConfirmed" = "unknown";

    vi.stubGlobal("fetch", async (path: string, init?: RequestInit) => {
      const url = String(path);
      if (url.includes("/channel")) return Response.json({ via: "lan", limited: false });
      if (url.includes("/session-messages")) {
        bodyCalls += 1;
        return readableBody(
          [{ seq: 1, role: "user", kind: "user", content: "original user text" }],
          declaration()
        );
      }
      if (url.includes("/antigravity/view?")) {
        viewCalls += 1;
        if (viewCalls === 1) return new Response(null, { status: 500 });
        // 标记核销后重验返回可写视图。
        return Response.json(writableControlView());
      }
      if (url.includes("/antigravity/receipt?")) {
        if (receiptMode === "manualConfirmed") {
          return Response.json({
            hostId,
            sessionId,
            actionId: oldActionId,
            state: "observed",
            manualConfirmed: true,
          });
        }
        return Response.json({
          hostId,
          sessionId,
          actionId: oldActionId,
          state: "unknown",
        });
      }
      if (url.endsWith("/antigravity/actions")) {
        const body = JSON.parse(String(init?.body));
        sentPosts.push({ actionId: body.actionId, text: body.text });
        return Response.json({
          hostId,
          sessionId,
          actionId: body.actionId,
          state: "unknown",
        });
      }
      throw new Error("unexpected fetch " + url);
    });

    render(renderDetail());
    // 正文可读 + 控制视图 500 → 进入恢复态（有核对送达、仅本地草稿），原消息仍可读。
    await screen.findByText("original user text");
    await screen.findByRole("button", { name: "核对送达" });
    expect(screen.getByRole("textbox", { name: "消息草稿" })).toBeEnabled();
    expect(screen.getByRole("button", { name: "发送" })).toBeDisabled();
    // 等待挂载自动核对 GET 完成，再点「核对送达」做核销。
    await waitFor(() => expect(screen.getByRole("button", { name: "核对送达" })).toBeEnabled());
    receiptMode = "manualConfirmed";
    fireEvent.click(screen.getByRole("button", { name: "核对送达" }));

    await waitFor(() => expect(recall(pendingKey)).toBeUndefined());
    // 核销后退出恢复，出现可写 textarea 与发送按钮。
    await waitFor(() => expect(screen.queryByTestId("agy-send-unavailable")).toBeNull());
    const box = await screen.findByRole("textbox", undefined, { timeout: 5000 });
    await waitFor(() => expect(screen.getByRole("button", { name: "发送" })).toBeVisible());
    fireEvent.change(box, { target: { value: "next independent message" } });
    fireEvent.click(screen.getByRole("button", { name: "发送" }));

    await waitFor(() => expect(sentPosts).toHaveLength(1));
    expect(sentPosts[0].text).toBe("next independent message");
    expect(sentPosts[0].actionId).not.toBe(oldActionId);
    expect(sentPosts[0].actionId).toMatch(
      /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i
    );
    expect(bodyCalls).toBeGreaterThan(0);
    expect(viewCalls).toBeGreaterThan(1);
  });

  it("agy_r3_detail_recovery_masks_ModePicker_PendingCard_and_PreviousDecisions_while_message_body_stays_readable", async () => {
    remember(pendingKey, oldActionId);
    const pending = {
      type: "permission" as const,
      id: "perm-1",
      revision: "rev-1",
      turn: "turn-1",
      summary: "Dangerous command pending approval",
      choices: ["approve", "reject"],
      questions: [],
    };
    const richControl = writableControlView({
      turn: "turn-1",
      currentMode: "plan",
      modes: ["plan", "auto"],
      modeRevision: "rev-1",
      allowed: ["send", "mode", "approve", "reject"],
      pending,
    });
    // 预置 PreviousDecisions 历史未决动作槽（非当前 pending 槽），使普通路径下 PreviousDecisions 有「核对结果」按钮。
    const epoch = currentPairingEpoch();
    const historyKey = JSON.stringify([
      epoch,
      hostId,
      sessionId,
      originalViewId,
      "turn-0",
      "perm-0",
      "rev-0",
      "deadbeef",
    ]);
    writePendingSlot(historyKey, {
      actionId: "99999999-8888-4777-8666-555555555555",
      kind: "approve",
      state: "unknown",
    });

    // 对照组：无 pending 标记、/antigravity/view 正常返回 richControl 时，ModePicker / PendingCard / PreviousDecisions 确实渲染，
    // 证明测试夹具本身具备这些写控件（避免「本来就不渲染」的假阴性）。
    const originalRender = renderDetail();
    void originalRender;
    vi.stubGlobal("fetch", async (path: string) => {
      const url = String(path);
      if (url.includes("/channel")) return Response.json({ via: "lan", limited: false });
      if (url.includes("/session-messages"))
        return readableBody(
          [{ seq: 1, role: "assistant", kind: "assistant", content: "Readable transcript body" }],
          declaration()
        );
      if (url.includes("/antigravity/view?")) return Response.json(richControl);
      if (url.includes("/antigravity/receipt?"))
        return Response.json({ hostId, sessionId, actionId: oldActionId, state: "unknown" });
      throw new Error("unexpected fetch " + url);
    });
    clearAgyMarkers();
    render(renderDetail());
    await screen.findByText("Readable transcript body");
    await screen.findByRole("button", { name: "允许一次" });
    // ModePicker 在 pending 存在时只读展示「模式:」标签（canSwitch 要求 !view.pending）。
    expect(screen.getByText("模式:")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "核对结果" })).toBeInTheDocument();
    cleanup();

    // ModePicker 切换按钮对照：去掉 pending 后 modeEnabled 为 true，「切换模式」按钮正常出现。
    clearAgyMarkers();
    clearPendingDrafts();
    vi.stubGlobal("fetch", async (path: string) => {
      const url = String(path);
      if (url.includes("/channel")) return Response.json({ via: "lan", limited: false });
      if (url.includes("/session-messages"))
        return readableBody(
          [{ seq: 1, role: "assistant", kind: "assistant", content: "Readable transcript body" }],
          declaration()
        );
      if (url.includes("/antigravity/view?"))
        return Response.json({ ...richControl, pending: undefined });
      if (url.includes("/antigravity/receipt?"))
        return Response.json({ hostId, sessionId, actionId: oldActionId, state: "unknown" });
      throw new Error("unexpected fetch " + url);
    });
    render(renderDetail());
    await screen.findByRole("button", { name: "切换模式" });
    cleanup();

    // 实验组（真正检验 `!recoveryEnabled` 门控的时序）：
    // 若 /view 一直 500，则 control/display 始终为 undefined，即便删掉 `!recoveryEnabled` 门控
    // ModePicker / PendingCard / PreviousDecisions 也不会渲染（假阳性）。
    // 真实风险时序：正文可读（recoveryBase=false，useControlView 正常拉取）+ pending 标记，
    // 首次 /view 500 → controlFailed=true → wantRecovery=true → latchedRecovery 锁存恢复态；
    // 随后重验使第二次 /view 返回 richControl → control/display 非空、controlFailed=false、
    // wantRecovery=false，但 latchedRecovery 保持 recoveryEnabled=true（不卸载核对组件/不中止在途确认）。
    // 此刻 control/display 已实际到位，若缺少 `!recoveryEnabled` 门控，三个写控件就会渲染出来。
    clearAgyMarkers();
    clearPendingDrafts();
    remember(pendingKey, oldActionId);
    writePendingSlot(historyKey, {
      actionId: "99999999-8888-4777-8666-555555555555",
      kind: "approve",
      state: "unknown",
    });
    const autoReceipt = agyDeferred<Response>();
    const manualReceipt = agyDeferred<Response>();
    const receiptSignals: AbortSignal[] = [];
    let viewCalls = 0;
    let secondViewDone = false;
    let receiptCalls = 0;
    vi.stubGlobal("fetch", async (path: string, init?: RequestInit) => {
      const url = String(path);
      if (url.includes("/channel")) return Response.json({ via: "lan", limited: false });
      if (url.includes("/session-messages"))
        return readableBody(
          [{ seq: 1, role: "assistant", kind: "assistant", content: "Readable transcript body" }],
          declaration()
        );
      if (url.includes("/antigravity/view?")) {
        viewCalls += 1;
        if (viewCalls === 1) return new Response(null, { status: 500 });
        const res = Response.json(richControl);
        // 包装 json() 以确认 useControlView 真正读取并消费了第二次视图响应。
        const originalJson = res.json.bind(res);
        res.json = async () => {
          const data = await originalJson();
          secondViewDone = true;
          return data;
        };
        return res;
      }
      if (url.includes("/antigravity/receipt?")) {
        receiptCalls += 1;
        receiptSignals.push(init?.signal as AbortSignal);
        return receiptCalls === 1 ? autoReceipt.promise : manualReceipt.promise;
      }
      throw new Error("unexpected fetch " + url);
    });

    render(renderDetail());
    await screen.findByText("Readable transcript body");
    // 首次 /view 失败 + 挂载自动核对在途 → 恢复栏出现（「核对送达」在 loading 时隐藏，用「未观察到」判定）。
    await screen.findByTestId("agy-confirm-not-observed", undefined, { timeout: 5000 });
    await waitFor(() => expect(receiptCalls).toBe(1));

    // 先结算自动核对为普通 unknown（保留标记），点「核对送达」发起手动 GET 使其在途，
    // 再触发 focus 重验，验证锁存恢复态下重验不中止在途请求。
    await act(async () => {
      autoReceipt.resolve(
        Response.json({ hostId, sessionId, actionId: oldActionId, state: "unknown" })
      );
    });
    const manualCheck = await screen.findByRole("button", { name: "核对送达" }, { timeout: 5000 });
    await waitFor(() => expect(manualCheck).toBeEnabled());
    fireEvent.click(manualCheck);
    await waitFor(() => expect(receiptCalls).toBe(2));

    await act(async () => {
      fireEvent.focus(window);
    });
    await waitFor(() => expect(viewCalls).toBeGreaterThanOrEqual(2));
    // 确认第二次 /view 已返回并经过 useControlView 状态提交（control/display 已非空），
    // 同时恢复栏仍在（证明 recoveryEnabled 仍为 true 而非恢复已退出导致的假通过）。
    await waitFor(() => {
      expect(secondViewDone).toBe(true);
      expect(screen.getByTestId("agy-confirm-not-observed")).toBeInTheDocument();
      expect(recall(pendingKey)).toBe(oldActionId);
      expect(screen.getByRole("textbox", { name: "消息草稿" })).toBeEnabled();
      expect(screen.getByRole("button", { name: "发送" })).toBeDisabled();
      // ModePicker 模式切换按钮与下拉框不出现。
      expect(screen.queryByRole("button", { name: "切换模式" })).toBeNull();
      expect(screen.queryByRole("combobox")).toBeNull();
      expect(screen.queryByText("模式:")).toBeNull();
      // PendingCard 决策按钮（允许一次 / 拒绝）与审批摘要不出现。
      expect(screen.queryByRole("button", { name: "允许一次" })).toBeNull();
      expect(screen.queryByRole("button", { name: "拒绝" })).toBeNull();
      expect(screen.queryByText("Dangerous command pending approval")).toBeNull();
      // PreviousDecisions：对照组已证明该 historyKey 槽会渲染「核对结果」按钮，此处必须不出现。
      expect(screen.queryByRole("button", { name: "核对结果" })).toBeNull();
      expect(screen.queryByRole("region", { name: "之前的操作" })).toBeNull();
      expect(screen.getByText("Readable transcript body")).toBeVisible();
    });
    expect(receiptSignals[1].aborted).toBe(false);
    // 收尾：结算在途 GET（返回 unknown 不清标记），避免悬挂 promise。
    await act(async () => {
      manualReceipt.resolve(
        Response.json({ hostId, sessionId, actionId: oldActionId, state: "unknown" })
      );
    });
  });
});
