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
};

function installServer(routes: Routes) {
  vi.stubGlobal("EventSource", MockEventSource as unknown as typeof EventSource);
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (init?.method === "POST" && url.endsWith("/verify")) {
        return json(routes.verify ?? { actionId: "x", state: "confirmed" });
      }
      if (init?.method === "POST") throw new Error(`Unexpected write: ${url}`);
      if (url.includes("/opencode/view"))
        return json({
          sessionId: session,
          bindingToken: binding,
          revision: 1,
          complete: true,
          capabilities: {
            send: { allowed: true, evidence: "prompt", reasonCode: null },
            permission_once: { allowed: true, evidence: "once", reasonCode: null },
            permission_always: { allowed: true, evidence: "always", reasonCode: null },
            permission_reject: { allowed: true, evidence: "reject", reasonCode: null },
            ...routes.capabilities,
          },
          readCapabilities: routes.readCapabilities ?? { readActionList: true },
          messages: [],
          pending: routes.pending ?? [],
          inbox: [],
          runtimeState: "ready",
          files: {},
          route: "opencode_native",
          routeReasonCode: null,
        });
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

  it("仍未确认：显示映射后的原因，关闭提醒移除此行（不重发）", async () => {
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
    // 关闭提醒：整行与本组件的「未确认动作」区一起收起，零额外 POST。
    fireEvent.click(screen.getByTestId("native-action-verify-dismiss"));
    expect(screen.queryByTestId("native-action-verify-note")).toBeNull();
    expect(screen.queryByTestId("native-action-anchor")).toBeNull();
    expect(screen.queryByTestId("native-unresolved-actions")).toBeNull();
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

  it("关闭全部：一键收起所有未确认动作行", async () => {
    addActionAnchor(session, { actionId: "act_all_a", kind: "decide", targetId: "per_a" });
    addActionAnchor(session, { actionId: "act_all_b", kind: "retract", targetId: "msg_b" });
    installServer({});
    render(<OpenCodeNativePanel sessionId={session} />);
    expect(await screen.findAllByTestId("native-action-anchor")).toHaveLength(2);
    fireEvent.click(screen.getByTestId("native-action-dismiss-all"));
    expect(screen.queryByTestId("native-action-anchor")).toBeNull();
    expect(screen.queryByTestId("native-unresolved-actions")).toBeNull();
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

  it("savePatterns 缺失或空数组：保持原样（不渲染模式行）", async () => {
    installServer({ pending: [permission()] });
    const view = render(<OpenCodeNativePanel sessionId={session} />);
    await screen.findByTestId("native-pending-permission-always-hint");
    expect(screen.queryByTestId("native-pending-permission-always-patterns")).toBeNull();
    view.unmount();

    installServer({ pending: [permission([])] });
    render(<OpenCodeNativePanel sessionId={session} />);
    await screen.findByTestId("native-pending-permission-always-hint");
    expect(screen.queryByTestId("native-pending-permission-always-patterns")).toBeNull();
  });
});
