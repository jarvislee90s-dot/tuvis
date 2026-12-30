// 2026-12-08 轻量收官回归：核对一次性反馈（成功移除+提示 / 失败原因+关闭提醒）、
// confirm-unknown 只在账本明确 runtimeDead 时出现、永久允许展示实际保存模式。
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import OpenCodeNativePanel from "@/mobile/OpenCodeNativePanel";
import { addActionAnchor, resetActionAnchorMemoryForTests } from "@/mobile/opencodeActionAnchors";
import i18n from "@/i18n";
import { MockEventSource } from "./eventSourceMock";
import { pinZhNavigator } from "./pinZhNavigator";

let unpin: () => void;
beforeAll(async () => {
  unpin = await pinZhNavigator();
});
afterAll(() => unpin());

const session = "sess-verify-feedback";
const binding = "bind-feedback";
const json = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status });

type Routes = {
  readCapabilities?: Record<string, boolean>;
  actionList?: Array<Record<string, unknown>>;
  verify?: unknown;
  pending?: unknown[];
  capabilities?: Record<string, unknown>;
  /** 首次 /view 延迟落地（模拟恢复挂载首帧绑定尚未确认的窗口）。 */
  viewGate?: Promise<Response> | null;
  /** /verify 延迟回包（模拟绑定落地后才返回的迟到核对）。 */
  verifyGate?: Promise<Response> | null;
  /** 依次返回的绑定序列（消费一个少一个；用尽后回落到 binding）。 */
  bindingSequence?: string[];
  /** 依次返回的 routeVersion 序列（消费一个少一个；用尽后回落到 1）。 */
  routeVersionSequence?: number[];
};

function installServer(routes: Routes) {
  vi.stubGlobal("EventSource", MockEventSource as unknown as typeof EventSource);
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (init?.method === "POST" && url.endsWith("/verify")) {
        if (routes.verifyGate) return routes.verifyGate;
        return json(routes.verify ?? { actionId: "x", state: "confirmed" });
      }
      if (init?.method === "POST") throw new Error(`Unexpected write: ${url}`);
      if (url.includes("/opencode/view")) {
        if (routes.viewGate) return routes.viewGate;
        const nextBinding = routes.bindingSequence?.length
          ? routes.bindingSequence.shift()!
          : binding;
        const nextRouteVersion = routes.routeVersionSequence?.length
          ? routes.routeVersionSequence.shift()!
          : 1;
        return json({
          sessionId: session,
          bindingToken: nextBinding,
          revision: 1,
          routeVersion: nextRouteVersion,
          revision: 1,
          complete: true,
          capabilities: {
            send: { allowed: true, evidence: "prompt", reasonCode: null },
            permission_once: { allowed: true, evidence: "once", reasonCode: null },
            permission_always: { allowed: true, evidence: "always", reasonCode: null },
            permission_reject: { allowed: true, evidence: "reject", reasonCode: null },
            ...routes.capabilities,
          },
          operationDecisions: {
            send: { compatibility: "supported", allowed: true, reasonCode: null },
            permission_once: { compatibility: "supported", allowed: true, reasonCode: null },
            permission_always: { compatibility: "supported", allowed: true, reasonCode: null },
            permission_reject: { compatibility: "supported", allowed: true, reasonCode: null },
          },
          permissionRulesKnown: true,
          readCapabilities: routes.readCapabilities ?? { readActionList: true },
          messages: [],
          pending: routes.pending ?? [],
          inbox: [],
          runtimeState: "ready",
          files: {},
          route: "opencode_native",
          routeReasonCode: null,
        });
      }
      if (url.includes("/opencode/agents")) return json({ current: "build", options: [] });
      if (url.includes("/opencode/outbox"))
        return json({ sessionId: session, revision: 0, paused: false, items: [] });
      if (url.includes("/opencode/actions?")) return json(routes.actionList ?? []);
      if (url.includes("/opencode/actions/")) return json({ actionId: "x", state: "unconfirmed" });
      throw new Error(`Unexpected request: ${url}`);
    })
  );
}

function verifyPostCount(): number {
  return vi
    .mocked(globalThis.fetch)
    .mock.calls.filter(
      ([input, init]) => init?.method === "POST" && String(input).endsWith("/verify")
    ).length;
}

beforeEach(() => {
  sessionStorage.clear();
  resetActionAnchorMemoryForTests();
  MockEventSource.reset();
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  sessionStorage.clear();
});

describe("「核对结果」一次性反馈", () => {
  it("核对成功：行移除 + 一次性「核对成功」提示（可关闭、不常驻）", async () => {
    addActionAnchor(session, { actionId: "act_ok", kind: "answer", targetId: "frm_ok" });
    installServer({ verify: { actionId: "act_ok", state: "confirmed" } });
    render(<OpenCodeNativePanel sessionId={session} />);
    await screen.findByTestId("native-action-anchor");
    fireEvent.click(screen.getByTestId("native-action-verify"));
    const notice = await screen.findByTestId("native-action-verify-success");
    expect(notice.textContent).toContain(
      i18n.t("mobile.openCodeNative.unresolvedActions.verifySucceeded")
    );
    expect(screen.queryByTestId("native-action-anchor")).toBeNull();
    // 可关闭：点掉后不再常驻
    fireEvent.click(screen.getByTestId("native-action-verify-success-dismiss"));
    expect(screen.queryByTestId("native-action-verify-success")).toBeNull();
  });

  it("核对成功提示自动淡出（约 4 秒）", async () => {
    addActionAnchor(session, { actionId: "act_ok2", kind: "answer", targetId: "frm_ok2" });
    installServer({ verify: { actionId: "act_ok2", state: "settled" } });
    render(<OpenCodeNativePanel sessionId={session} />);
    await screen.findByTestId("native-action-anchor");
    fireEvent.click(screen.getByTestId("native-action-verify"));
    await screen.findByTestId("native-action-verify-success");
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 4_200));
    });
    expect(screen.queryByTestId("native-action-verify-success")).toBeNull();
  });

  it("仍未确认：显示映射后的原因，关闭提醒只收起提示并保留恢复入口（不重发）", async () => {
    addActionAnchor(session, { actionId: "act_lost", kind: "decide", targetId: "per_lost" });
    installServer({
      verify: { actionId: "act_lost", state: "unconfirmed", reasonCode: "write_refused" },
    });
    render(<OpenCodeNativePanel sessionId={session} />);
    await screen.findByTestId("native-action-anchor");
    fireEvent.click(screen.getByTestId("native-action-verify"));
    const note = await screen.findByTestId("native-action-verify-unconfirmed");
    expect(note.textContent).toBe(
      i18n.t("mobile.openCodeNative.unresolvedActions.reason.writeRefused")
    );
    // 行在核对失败时保留（锚未收敛）
    expect(screen.getByTestId("native-action-anchor")).toBeTruthy();
    // 关闭提醒不能隐藏未决锁和恢复入口，零额外 POST。
    fireEvent.click(screen.getByTestId("native-action-verify-dismiss"));
    expect(screen.queryByTestId("native-action-verify-note")).toBeNull();
    expect(screen.getAllByTestId("native-action-verify")).toHaveLength(1);
    expect(screen.getAllByTestId("native-action-abandon")).toHaveLength(1);
    expect(screen.getByTestId("native-unresolved-actions")).toBeVisible();
    expect(verifyPostCount()).toBe(1);
    // 只是本地 UI 收起：重新挂载后锚仍在、仍可核对（账本/动作未改写）。
    cleanup();
    render(<OpenCodeNativePanel sessionId={session} />);
    expect(await screen.findByTestId("native-action-anchor")).toBeTruthy();
  });

  it("未确认动作出现后自动只读核对一次（测试缩短延迟）", async () => {
    addActionAnchor(session, { actionId: "act_auto", kind: "answer", targetId: "frm_auto" });
    installServer({
      verify: { actionId: "act_auto", state: "unconfirmed", reasonCode: "write_refused" },
    });
    render(<OpenCodeNativePanel sessionId={session} autoVerifyDelayMs={30} />);
    await screen.findByTestId("native-action-anchor");
    const note = await screen.findByTestId("native-action-verify-unconfirmed");
    expect(note.textContent).toBe(
      i18n.t("mobile.openCodeNative.unresolvedActions.reason.writeRefused")
    );
    expect(verifyPostCount()).toBe(1);
    // 自动核对只做一次：行仍未确认也不再周期性重试，避免一直挂着。
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 120));
    });
    expect(verifyPostCount()).toBe(1);
  });

  it("关闭全部：收起核对提示，保留所有未确认动作的恢复入口", async () => {
    addActionAnchor(session, { actionId: "act_all_a", kind: "decide", targetId: "per_a" });
    addActionAnchor(session, { actionId: "act_all_b", kind: "retract", targetId: "msg_b" });
    installServer({});
    render(<OpenCodeNativePanel sessionId={session} />);
    expect(await screen.findAllByTestId("native-action-anchor")).toHaveLength(2);
    fireEvent.click(screen.getByTestId("native-action-dismiss-all"));
    expect(screen.getAllByTestId("native-action-verify")).toHaveLength(2);
    expect(screen.getAllByTestId("native-action-abandon")).toHaveLength(2);
    expect(screen.getByTestId("native-unresolved-actions")).toBeVisible();
    expect(verifyPostCount()).toBe(0);
  });

  // 独立复审：稳定态「原因被丢」的候选根因 = 核对在首次 /view 确认绑定之前发起，
  // 迟到结果被绑定代际闸丢弃。本用例在绑定落地前点核对，断言未确认原因必须保留、
  // 只发一次 /verify、零重投。若真因不是该时序，本用例保持绿且不改弱原断言。
  it("首次 /view 绑定落地前进核对：原因保留、只发一次 /verify、零重投", async () => {
    addActionAnchor(session, { actionId: "act_early", kind: "answer", targetId: "frm_early" });
    let releaseView!: (response: Response) => void;
    const viewGate = new Promise<Response>((resolve) => {
      releaseView = resolve;
    });
    let releaseVerify!: (response: Response) => void;
    const verifyGate = new Promise<Response>((resolve) => {
      releaseVerify = resolve;
    });
    installServer({
      viewGate,
      verifyGate,
      verify: { actionId: "act_early", state: "unconfirmed", reasonCode: "write_refused" },
    });
    render(<OpenCodeNativePanel sessionId={session} />);
    // 绑定未落地：锚行来自本机存储，核对入口必须已可点。
    await screen.findByTestId("native-action-anchor");
    expect(verifyPostCount()).toBe(0);
    fireEvent.click(screen.getByTestId("native-action-verify"));
    await waitFor(() => expect(verifyPostCount()).toBe(1));

    // 绑定随后落地：迟到核对结果要么已落地，要么按代际丢弃后仍保留原因。
    releaseView(
      json({
        sessionId: session,
        bindingToken: binding,
        revision: 1,
        complete: true,
        capabilities: {
          send: { allowed: true, evidence: "prompt", reasonCode: null },
          permission_once: { allowed: true, evidence: "once", reasonCode: null },
          permission_always: { allowed: true, evidence: "always", reasonCode: null },
          permission_reject: { allowed: true, evidence: "reject", reasonCode: null },
        },
        readCapabilities: { readActionList: true },
        messages: [],
        pending: [],
        inbox: [],
        runtimeState: "ready",
        files: {},
        route: "opencode_native",
        routeReasonCode: null,
      })
    );
    // 绑定随后落地。此处只能等待「首个 /view 已绑定就绪」这一可观察事实
    // （data-route 由 unclaimed 翻为 opencode_native），不能等待未确认回执——
    // verify 回包此时仍被 verifyGate 扣着。
    await waitFor(() =>
      expect(screen.getByTestId("opencode-native-panel")).toHaveAttribute(
        "data-route",
        "opencode_native"
      )
    );
    // 首绑就绪时：核对尚未回包 → 不允许出现任何核对结果 note；锚必须仍在；POST 仍一次。
    expect(screen.queryByTestId("native-action-verify-note")).toBeNull();
    expect(screen.getByTestId("native-action-anchor")).toBeTruthy();
    expect(verifyPostCount()).toBe(1);

    // 绑定落地后才放行 /verify 回包（真实迟到形态）。
    releaseVerify(
      json({ actionId: "act_early", state: "unconfirmed", reasonCode: "write_refused" })
    );
    const late = await screen.findByTestId("native-action-verify-unconfirmed");
    expect(late.textContent).toBe(
      i18n.t("mobile.openCodeNative.unresolvedActions.reason.writeRefused")
    );
    expect(verifyPostCount()).toBe(1);

    // 重挂：锚仍在、原因语义仍可重新核对；只读核对不得因重挂自动重投。
    cleanup();
    render(<OpenCodeNativePanel sessionId={session} />);
    expect(await screen.findByTestId("native-action-anchor")).toBeTruthy();
    expect(verifyPostCount()).toBe(1);
    expect(
      vi.mocked(globalThis.fetch).mock.calls.filter(([, init]) => init?.method === "POST")
    ).toHaveLength(1);
  });

  // 首绑采纳例外只允许跨过「一次」null→绑定。真实换绑（绑定期内 routeVersion/绑定再变）
  // 不得被该例外放行——此处构造「核对在途时发生第二次绑定变化」，断言迟到结果被丢弃。
  it("换绑在途时迟到核对不得借首绑例外落地（原因不显示）", async () => {
    addActionAnchor(session, { actionId: "act_rebind", kind: "answer", targetId: "frm_rebind" });
    // /view 依次给：首绑 A、换绑 B。routeVersion 同步前移，逼近真实换代形态。
    installServer({
      bindingSequence: ["bind-first", "bind-rebound"],
      routeVersionSequence: [1, 2],
      verify: { actionId: "act_rebind", state: "unconfirmed", reasonCode: "write_refused" },
    });
    render(<OpenCodeNativePanel sessionId={session} />);
    await screen.findByTestId("native-action-anchor");
    await waitFor(() =>
      expect(screen.getByTestId("opencode-native-panel")).toHaveAttribute(
        "data-route",
        "opencode_native"
      )
    );

    // 用 SSE 修订信号触发第二次 /view（换绑），让绑定代际在核对在途时前进两段。
    let releaseVerify!: (response: Response) => void;
    const verifyGate = new Promise<Response>((resolve) => {
      releaseVerify = resolve;
    });
    // 记录每次 /view 携带的 expected-binding 头（诊断用）；真正的「第二次绑定已被
    // 采纳」证据在 SSE 重订阅 URL 上——effect 依赖 binding，采纳必然新开连接。
    const expectedBindings: string[] = [];
    vi.mocked(globalThis.fetch).mockImplementation(async (input, init) => {
      const url = String(input);
      if (init?.method === "POST" && url.endsWith("/verify")) return verifyGate;
      if (init?.method === "POST") throw new Error(`Unexpected write: ${url}`);
      if (url.includes("/opencode/view")) {
        const headers = (init?.headers ?? {}) as Record<string, string>;
        expectedBindings.push(headers["X-OpenCode-Expected-Binding"] ?? "");
        const nextBinding =
          vi
            .mocked(globalThis.fetch)
            .mock.calls.filter(([u]) => String(u).includes("/opencode/view")).length > 1
            ? "bind-rebound"
            : "bind-first";
        return json({
          sessionId: session,
          bindingToken: nextBinding,
          revision: 2,
          routeVersion: nextBinding === "bind-rebound" ? 2 : 1,
          complete: true,
          capabilities: {
            send: { allowed: true, evidence: "prompt", reasonCode: null },
            permission_once: { allowed: true, evidence: "once", reasonCode: null },
            permission_always: { allowed: true, evidence: "always", reasonCode: null },
            permission_reject: { allowed: true, evidence: "reject", reasonCode: null },
          },
          readCapabilities: { readActionList: true },
          messages: [],
          pending: [],
          inbox: [],
          runtimeState: "ready",
          files: {},
          route: "opencode_native",
          routeReasonCode: null,
        });
      }
      return json({});
    });
    fireEvent.click(screen.getByTestId("native-action-verify"));
    await waitFor(() => expect(verifyPostCount()).toBe(1));

    // 触发换绑：SSE revision 前移 → hook 用旧绑定重拉，发现绑定已变 → 清绑定重拉 →
    // 采纳 bind-rebound。采用后 SSE effect 以新绑定重订阅（URL 带 expected_binding_token），
    // 这是「第二次绑定确实生效、代际链多段前进」的可观察证据；若无此断言，本用例可能
    // 因从未换代而空转通过，不能构成对首绑例外的守卫。
    const es = MockEventSource.latest();
    act(() => es.emit("revision", 2));
    await waitFor(() =>
      expect(MockEventSource.instances.some((s) => s.url.includes("bind-rebound"))).toBe(true)
    );
    expect(
      vi.mocked(globalThis.fetch).mock.calls.filter(([u]) => String(u).includes("/opencode/view"))
        .length
    ).toBeGreaterThan(1);

    releaseVerify(
      json({ actionId: "act_rebind", state: "unconfirmed", reasonCode: "write_refused" })
    );
    // 迟到结果不得借首绑例外落地：不显示原因 note。
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 50));
    });
    expect(screen.queryByTestId("native-action-verify-unconfirmed")).toBeNull();
    expect(verifyPostCount()).toBe(1);
  });

  it("未收录原因码用通用句，不上屏机器串", async () => {
    addActionAnchor(session, { actionId: "act_odd", kind: "answer", targetId: "frm_odd" });
    installServer({
      verify: { actionId: "act_odd", state: "unconfirmed", reasonCode: "SOME_UNKNOWN_CODE" },
    });
    render(<OpenCodeNativePanel sessionId={session} />);
    await screen.findByTestId("native-action-anchor");
    fireEvent.click(screen.getByTestId("native-action-verify"));
    const note = await screen.findByTestId("native-action-verify-unconfirmed");
    expect(note.textContent).toBe(
      i18n.t("mobile.openCodeNative.unresolvedActions.verifyStillUnconfirmed")
    );
    expect(note.textContent).not.toContain("SOME_UNKNOWN_CODE");
  });
});

describe("confirm-unknown 只在 runtimeDead 时出现", () => {
  it("账本行缺失 runtimeDead（未判定）不提前出现确认出口", async () => {
    installServer({
      readCapabilities: { readActionList: true, confirmUnknown: true },
      actionList: [{ actionId: "server_row", operation: "decide", state: "unconfirmed" }],
    });
    render(<OpenCodeNativePanel sessionId={session} />);
    const row = await screen.findByTestId("native-action-anchor");
    expect(within(row).queryByTestId("native-action-confirm-unknown")).toBeNull();
    expect(within(row).getByTestId("native-action-verify")).toBeTruthy();
  });

  it("账本明确 runtimeDead=true 时出现确认出口", async () => {
    installServer({
      readCapabilities: { readActionList: true, confirmUnknown: true },
      actionList: [
        { actionId: "dead_row", operation: "decide", state: "unconfirmed", runtimeDead: true },
      ],
    });
    render(<OpenCodeNativePanel sessionId={session} />);
    const row = await screen.findByTestId("native-action-anchor");
    await waitFor(() =>
      expect(within(row).getByTestId("native-action-confirm-unknown")).toBeInTheDocument()
    );
  });
});

describe("永久允许：展示实际保存的规则模式", () => {
  const permission = (savePatterns?: string[]) => ({
    kind: "permission" as const,
    id: "per_always",
    title: "允许读取 secret.env",
    decisions: ["once", "always", "reject"],
    context_token: "ctx_always",
    ...(savePatterns === undefined ? {} : { savePatterns }),
  });

  it("savePatterns 非空：红卡标出实际保存模式", async () => {
    installServer({ pending: [permission(["cat *", "read *.env"])] });
    render(<OpenCodeNativePanel sessionId={session} />);
    const patterns = await screen.findByTestId("native-pending-permission-always-patterns");
    expect(patterns.textContent).toBe(
      i18n.t("mobile.openCodeNative.pending.alwaysRulePatterns", {
        patterns: "cat *, read *.env",
      })
    );
    expect(patterns.closest('[data-testid="native-pending-permission"]')).not.toBeNull();
  });

  it("savePatterns 缺失或空数组：不提供永久允许或模式行", async () => {
    installServer({ pending: [permission()] });
    const view = render(<OpenCodeNativePanel sessionId={session} />);
    await screen.findByTestId("native-pending-permission");
    expect(screen.queryByTestId("native-pending-permission-always-hint")).toBeNull();
    expect(screen.getAllByTestId("native-decision").map((b) => b.dataset.decision)).toEqual([
      "once",
      "reject",
    ]);
    expect(screen.queryByTestId("native-pending-permission-always-patterns")).toBeNull();
    view.unmount();

    installServer({ pending: [permission([])] });
    render(<OpenCodeNativePanel sessionId={session} />);
    await screen.findByTestId("native-pending-permission");
    expect(screen.queryByTestId("native-pending-permission-always-hint")).toBeNull();
    expect(screen.getAllByTestId("native-decision").map((b) => b.dataset.decision)).toEqual([
      "once",
      "reject",
    ]);
    expect(screen.queryByTestId("native-pending-permission-always-patterns")).toBeNull();
  });
});
