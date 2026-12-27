import { act, cleanup, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import AntigravityDetail from "@/mobile/AntigravityDetail";
import { clearAgyMarkers, prefix, recall, remember } from "@/mobile/antigravity/markers";
import { clearDrafts } from "@/mobile/antigravity/drafts";
import { clearPendingDrafts } from "@/mobile/antigravity/pendingDrafts";
import { currentPairingEpoch } from "@/mobile/pairing-epoch";
import type { Session } from "@/types/session";
import i18n from "@/i18n";

const hostId = "host";
const sessionId = "sid";

const cliSession = {
  id: sessionId,
  agentType: "antigravity",
  form: "cli",
  status: "idle",
  pid: 1,
  projectPath: "/tmp",
  projectName: "Demo",
  lastMessage: "仅最后一句摘要",
} as Session;

function readonlyDeclaration(overrides: Record<string, unknown> = {}) {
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

function bodyResponse(
  control: Record<string, unknown> = readonlyDeclaration(),
  extraMeta: Record<string, unknown> = {},
  messages: unknown[] = [
    { seq: 1, role: "user", kind: "user", content: "正文第一行", ts: 1700000000000 },
  ]
) {
  return Response.json({
    hostId,
    antigravity: {
      sessionId,
      form: "cli",
      reason: "recorded",
      pending: false,
      capabilities: {
        read: true,
        send: false,
        queue: false,
        stop: false,
        approval: false,
        question: false,
        plan: false,
      },
      control,
      ...extraMeta,
    },
    messages,
    truncated: false,
  });
}

function installFetch(
  viewResponses: Array<Record<string, unknown> | Response>,
  body?: () => Response
) {
  const viewUrls: string[] = [];
  const viewSignals: AbortSignal[] = [];
  let viewIdx = 0;
  const fetchMock = vi.fn(async (input: string | URL | Request, init?: RequestInit) => {
    const url = String(input);
    if (url.includes("/channel")) return Response.json({ via: "lan", limited: false });
    if (url.includes("/antigravity/receipt?")) {
      const u = new URL(url, "https://local.test");
      return Response.json({
        hostId,
        sessionId,
        actionId: u.searchParams.get("action_id"),
        state: "unknown",
      });
    }
    if (url.includes("/session-messages")) {
      return body ? body() : bodyResponse();
    }
    if (url.includes("/antigravity/view?")) {
      viewUrls.push(url);
      if (init?.signal) viewSignals.push(init.signal);
      const item = viewResponses[Math.min(viewIdx, viewResponses.length - 1)];
      viewIdx += 1;
      if (item instanceof Response) return item;
      return Response.json(item);
    }
    if (url.includes("/antigravity/files")) {
      return Response.json({ hostId, sessionId, files: [] });
    }
    throw new Error("unexpected fetch " + url);
  });
  vi.stubGlobal("fetch", fetchMock);
  return { fetchMock, viewUrls, viewSignals };
}

function renderDetail(sessionOverrides: Partial<Session> = {}) {
  return render(
    <AntigravityDetail
      session={{ ...cliSession, ...sessionOverrides }}
      expectedHostId={hostId}
      onBack={() => {}}
    />
  );
}

beforeAll(async () => {
  await i18n.changeLanguage("zh");
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  clearAgyMarkers();
  clearDrafts();
  clearPendingDrafts();
  sessionStorage.clear();
});

describe("agy_r4_t07_cli_send_state_mapping", () => {
  const cases: Array<{
    sendState: string;
    allowedReasons: string[];
    legacyConflictingReason?: string;
  }> = [
    {
      sendState: "device_unauthorized",
      allowedReasons: ["device_unauthorized", "dev_test_required"],
      legacyConflictingReason: "send_channel_missing",
    },
    { sendState: "action_pending", allowedReasons: ["action_pending", "pending"] },
    { sendState: "window_busy", allowedReasons: ["window_busy", "busy"] },
    { sendState: "config_incomplete", allowedReasons: ["config_incomplete"] },
    { sendState: "window_unverified", allowedReasons: ["window_unverified", "unverified"] },
    { sendState: "body_only", allowedReasons: ["body_only", "send_channel_missing"] },
    { sendState: "takeover_disabled", allowedReasons: ["takeover_disabled"] },
  ];

  for (const { sendState, allowedReasons, legacyConflictingReason } of cases) {
    it(`agy_r4_t07_sendState_${sendState}_maps_to_matching_reason`, async () => {
      installFetch([
        {
          ...readonlyDeclaration(),
          phase: "idle",
          sendState,
          ...(legacyConflictingReason ? { reason: legacyConflictingReason } : {}),
        },
      ]);

      renderDetail();
      await screen.findByText("正文第一行");

      await waitFor(() => {
        const el = screen.getByTestId("agy-send-unavailable");
        expect(allowedReasons).toContain(el.getAttribute("data-reason"));
      });
      const el = screen.getByTestId("agy-send-unavailable");
      expect(el.getAttribute("data-reason")).not.toBe("noCapability");
      if (legacyConflictingReason) {
        expect(el.getAttribute("data-reason")).not.toBe("send_channel_missing");
      }
      // 若使用 sendState 原值作 data-reason，对应 i18n 文案必须存在（不能裸 key 上屏）
      const attr = el.getAttribute("data-reason")!;
      if (attr === sendState) {
        const key = `mobile.antigravity.sendUnavailable.${sendState}`;
        expect(i18n.exists(key), `缺少 i18n 文案 ${key}`).toBe(true);
        expect(el.textContent?.trim().length ?? 0).toBeGreaterThan(0);
        expect(el.textContent?.trim()).not.toBe(key);
      }
    });
  }

  it("agy_r4_t07_legacy_reason_fallback_when_sendState_absent", async () => {
    installFetch([
      {
        ...readonlyDeclaration(),
        phase: "idle",
        reason: "dev_test_required",
      },
    ]);
    renderDetail();
    await screen.findByText("正文第一行");
    await waitFor(() =>
      expect(screen.getByTestId("agy-send-unavailable")).toHaveAttribute(
        "data-reason",
        "dev_test_required"
      )
    );
  });
});

describe("agy_r4_t06_verified_body_rendering", () => {
  it("agy_r4_t06_renders_user_assistant_bubbles_tool_message_timestamps_and_order", async () => {
    const t1 = new Date(2023, 10, 15, 6, 13, 20, 123).getTime();
    const t2 = new Date(2023, 10, 15, 6, 14, 21, 456).getTime();
    installFetch([], () =>
      bodyResponse(readonlyDeclaration(), { readLevel: "verified_record", missingEvidence: [] }, [
        { seq: 1, role: "user", kind: "user", content: "测试", ts: t1 },
        {
          seq: 2,
          role: "tool",
          kind: "tool-result",
          toolName: "Bash",
          content: "连接检查完成",
          ts: t1 + 1000,
        },
        {
          seq: 3,
          role: "assistant",
          kind: "assistant",
          content: "你好！连接正常，随时可以开始。",
          ts: t2,
        },
      ])
    );

    renderDetail();
    const userBubble = await screen.findByTestId("msg-1");
    const toolMsg = await screen.findByTestId("msg-2");
    const assistantBubble = await screen.findByTestId("msg-3");

    expect(userBubble.textContent).toContain("测试");
    expect(assistantBubble.textContent).toContain("你好！连接正常，随时可以开始。");
    for (const [bubble, side, ms, full] of [
      [userBubble, "user", t1, "2023-11-15 06:13:20"],
      [assistantBubble, "assistant", t2, "2023-11-15 06:14:21"],
    ] as const) {
      expect(bubble.querySelectorAll("time")).toHaveLength(1);
      const time = bubble.querySelector(`[data-message-actions="${side}"] time`);
      expect(time).toHaveAttribute("datetime", new Date(ms).toISOString());
      expect(time?.textContent).toBe(full.slice(0, -3));
      expect(time).toHaveAccessibleName(expect.stringContaining(full));
      expect(time).toHaveAttribute("title", expect.stringContaining(full));
      expect(bubble.querySelector('[data-testid="message-role"]')).toBeNull();
    }
    expect(toolMsg.querySelector("time, [data-message-actions]")).toBeNull();
    expect(toolMsg).toBeInTheDocument();

    const area = screen.getByTestId("message-area");
    const ordered = Array.from(area.querySelectorAll("[data-testid^='msg-']")).map((n) =>
      n.getAttribute("data-testid")
    );
    expect(ordered.indexOf("msg-1")).toBeLessThan(ordered.indexOf("msg-2"));
    expect(ordered.indexOf("msg-2")).toBeLessThan(ordered.indexOf("msg-3"));
    expect(area.textContent).not.toBe("仅最后一句摘要");
  });
});

describe("agy_r4_t07_recovery_latch_with_control_polling", () => {
  it("agy_r4_t07_latched_recovery_not_cleared_by_15s_poll_view_success", async () => {
    const viewId = "v-orig";
    const oldActionId = "11111111-2222-4333-8444-555555555555";
    const pendingKey = prefix + JSON.stringify([hostId, sessionId, "cli", "send", viewId]);
    remember(pendingKey, oldActionId);

    let viewCalls = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: string | URL | Request, init?: RequestInit) => {
        const url = String(input);
        if (url.includes("/channel")) return Response.json({ via: "lan", limited: false });
        if (url.includes("/session-messages")) return bodyResponse(readonlyDeclaration());
        if (url.includes("/antigravity/view?")) {
          viewCalls += 1;
          if (viewCalls === 1) return new Response(null, { status: 500 });
          return Response.json({
            hostId,
            sessionId,
            form: "cli",
            viewId: "v-writable",
            binding: "ticket-writable",
            turn: "turn-1",
            phase: "idle",
            allowed: ["send"],
          });
        }
        if (url.includes("/antigravity/receipt?")) {
          const u = new URL(url, "https://local.test");
          expect(init?.method ?? "GET").toBe("GET");
          return Response.json({
            hostId,
            sessionId,
            actionId: u.searchParams.get("action_id"),
            state: "unknown",
          });
        }
        if (url.includes("/antigravity/files"))
          return Response.json({ hostId, sessionId, files: [] });
        throw new Error("unexpected fetch " + url);
      })
    );

    renderDetail();
    await screen.findByTestId("agy-confirm-not-observed", undefined, { timeout: 5000 });
    await waitFor(() => expect(viewCalls).toBeGreaterThanOrEqual(1));

    vi.useFakeTimers({
      toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval", "Date"],
    });
    try {
      // 在 fake clock 下触发一次前台 focus，令 useControlView 重取并据此在 fake clock 上排 15s 周期。
      await act(async () => {
        window.dispatchEvent(new Event("focus"));
        for (let i = 0; i < 8; i++) await Promise.resolve();
      });
      await act(async () => {
        vi.advanceTimersByTime(16000);
        for (let i = 0; i < 10; i++) await Promise.resolve();
      });
      await act(async () => {
        for (let i = 0; i < 10; i++) await Promise.resolve();
      });

      expect(
        viewCalls,
        "失败后/前台应通过定时器或恢复机制发起后续 /view 核验"
      ).toBeGreaterThanOrEqual(2);
      expect(recall(pendingKey)).toBe(oldActionId);
      expect(screen.getByTestId("agy-confirm-not-observed")).toBeInTheDocument();
      expect(screen.getByRole("textbox", { name: "消息草稿" })).toBeEnabled();
      expect(screen.getByRole("button", { name: "发送" })).toBeDisabled();
    } finally {
      vi.useRealTimers();
    }
    void currentPairingEpoch();
  });
});
