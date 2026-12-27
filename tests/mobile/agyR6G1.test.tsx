import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import i18n from "@/i18n";
import SessionDetail from "@/mobile/SessionDetail";
import { advancePairingEpoch } from "@/mobile/pairing-epoch";
import type { Session } from "@/types/session";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

const editor = () => screen.getByRole("textbox");
const send = () => screen.getByRole("button", { name: "发送" });
const reason = () => screen.getByTestId("agy-send-unavailable").dataset.reason;
const type = (value: string) => fireEvent.change(editor(), { target: { value } });
const tick = (ms: number) =>
  act(async () => {
    await vi.advanceTimersByTimeAsync(ms);
  });
const retry = () =>
  act(async () => {
    fireEvent.click(screen.getByTestId("agy-recheck"));
  });
const focus = () =>
  act(async () => {
    fireEvent.focus(window);
  });
const blur = () =>
  act(async () => {
    fireEvent.blur(window);
  });

function decision(reasonCode: string, recovery = "recheck") {
  return {
    availability:
      reasonCode === "ready"
        ? "ready"
        : reasonCode === "check_required"
          ? "needs_check"
          : "blocked",
    reasonCode,
    recovery,
    generationRef: "g",
  };
}
const denied = (code: string, recovery?: string) => ({
  phase: "unknown",
  allowed: [],
  sendState: "window_unverified",
  operationStatus: { send: decision(code, recovery) },
});
const ready = (ticket: number) => ({
  phase: "idle",
  turn: "turn",
  binding: "s-ticket-" + ticket,
  viewId: "original",
  allowed: ["send"],
  sendState: "ready",
  operationStatus: { send: decision("ready", "none") },
});

// 只替换 HTTP；真实详情、配对代际、声明解析、资格查询、诊断与编辑器一起运行。
async function paired() {
  await i18n.changeLanguage("zh");
  advancePairingEpoch();
  vi.useFakeTimers();
  let hidden = false;
  const hasFocus = vi.spyOn(document, "hasFocus").mockReturnValue(false);
  vi.spyOn(document, "hidden", "get").mockImplementation(() => hidden);
  const hostId = "shadow-g1";
  const views: { finish: (value: object | number) => void; signal?: AbortSignal | null }[] = [];
  const unexpected: string[] = [];
  const body = { declared: true, scoped: true, n: 0 };
  vi.stubGlobal("fetch", async (input: string, init?: RequestInit) => {
    const url = new URL(input, location.origin);
    const sessionId = url.searchParams.get("session_id");
    const target = {
      sessionId,
      hostId,
      form: "cli",
      draftScope: body.scoped ? "a".repeat(64) : undefined,
    };
    if (!init?.method || init.method === "GET") {
      if (url.pathname.endsWith("/channel")) return Response.json({ via: "lan", limited: false });
      if (url.pathname.endsWith("/session-messages/guarded"))
        return Response.json({
          hostId,
          messages: [{ seq: 0, kind: "user", role: "user", content: "hi " + ++body.n }],
          antigravity: {
            ...target,
            reason: "recorded",
            pending: false,
            capabilities: { read: true },
            operationStatus: { send: decision("check_required") },
            control: body.declared
              ? { ...target, phase: "unknown", allowed: [], reason: "antigravity_read_only" }
              : undefined,
          },
        });
      if (url.pathname.endsWith("/antigravity/view"))
        return new Promise<Response>((resolve) => {
          views.push({
            signal: init?.signal,
            finish: (value) =>
              resolve(
                typeof value === "number"
                  ? new Response(null, { status: value })
                  : Response.json({ ...target, ...value })
              ),
          });
        });
    }
    unexpected.push(url.pathname);
    return new Response(null, { status: 500 });
  });
  const detail = (id = "A", refreshSignal = 0) => (
    <SessionDetail
      session={
        {
          id,
          agentType: "antigravity",
          form: "cli",
          status: "idle",
          pid: 17,
          projectPath: "/same",
        } as Session
      }
      expectedHostId={hostId}
      refreshSignal={refreshSignal}
      onBack={() => {}}
    />
  );
  const page = render(detail());
  await act(async () => {});
  expect(views).toHaveLength(1);
  return {
    body,
    views,
    hasFocus,
    unexpected,
    show: (id: string, n = 0) => act(async () => page.rerender(detail(id, n))),
    visibility: (next: boolean) =>
      act(async () => {
        hidden = next;
        document.dispatchEvent(new Event("visibilitychange"));
      }),
    reply: (value: object | number, index = views.length - 1) =>
      act(async () => views[index].finish(value)),
  };
}

it("agy_r6_t03_04_check_terminates visible without focus and manual retry", async () => {
  const h = await paired();
  await h.reply(ready(1));
  type("draft");
  expect(send()).toBeEnabled();
  await blur();
  expect(send()).toBeDisabled();
  expect(reason()).not.toBe("checking");
  await h.visibility(true);
  await h.visibility(false);
  expect(h.views).toHaveLength(2);
  await h.reply(denied("peer_unverified"));
  expect(reason()).toBe("peer_unverified");
  await retry();
  expect(h.views).toHaveLength(3);
  await h.reply(ready(2));
  expect(send()).toBeDisabled();
  expect(reason()).not.toBe("checking");
  h.hasFocus.mockReturnValue(true);
  await retry();
  expect(h.views).toHaveLength(4);
  expect(send()).toBeDisabled();
  await h.reply(ready(3));
  expect(send()).toBeEnabled();
  expect(editor()).toHaveValue("draft");
  expect(h.unexpected).toEqual([]);
});

it("agy_r6_t03_04_check_terminates automatic recheck retains first refusal across timeout and 503", async () => {
  const h = await paired();
  type("draft");
  expect(reason()).toBe("checking");
  await h.show("A", 1);
  expect(screen.getByText("hi 2")).toBeVisible();
  expect(h.views).toHaveLength(1);
  await h.reply(denied("peer_unverified"));
  expect(reason()).toBe("peer_unverified");
  await tick(15000);
  expect(h.views).toHaveLength(2);
  expect(reason()).toBe("peer_unverified");
  await tick(8000);
  expect(h.views[1].signal?.aborted).toBe(true);
  expect(reason()).toBe("peer_unverified");
  await tick(15000);
  expect(h.views).toHaveLength(3);
  await h.reply(503);
  expect(reason()).toBe("peer_unverified");
  await retry();
  await h.reply(503);
  expect(reason()).toBe("unavailable");
  await retry();
  await tick(8000);
  expect(reason()).toBe("request_timeout");
  await h.reply(ready(1), 1);
  expect(reason()).toBe("request_timeout");
  expect(editor()).toHaveValue("draft");
  expect(send()).toBeDisabled();
  expect(h.unexpected).toEqual([]);
});

it("agy_r6_t03_04_check_terminates focus on editor after blur rechecks without reviving a ticket", async () => {
  const h = await paired();
  await h.reply(ready(1));
  type("draft");
  await blur();
  h.hasFocus.mockReturnValue(true);
  fireEvent.focusIn(editor());
  expect(h.views).toHaveLength(2);
  expect(send()).toBeDisabled();
  await h.reply(ready(2));
  expect(send()).toBeEnabled();
  await focus();
  await h.show("B");
  expect(editor()).toHaveValue("");
  await h.reply(denied("contract_unknown"));
  await h.show("A");
  expect(editor()).toHaveValue("draft");
  expect(send()).toBeDisabled();
  await h.reply(denied("peer_unverified"));
  await h.reply(ready(3), 2);
  expect(reason()).toBe("peer_unverified");
  expect(send()).toBeDisabled();
  expect(h.unexpected).toEqual([]);
});

function tryBlocked() {
  expect(send()).toBeDisabled();
  fireEvent.click(send());
  fireEvent.keyDown(editor(), { key: "Enter", ctrlKey: true });
  const files = [new File(["x"], "draft.txt")];
  fireEvent.paste(editor(), { clipboardData: { files } });
  fireEvent.drop(editor(), { dataTransfer: { files } });
}

it("agy_r6_t07_05_requesting_device same host and target require fresh authorization on each device", async () => {
  const h = await paired();
  const refused = {
    ...denied("dev_test_required", "authorize"),
    sendState: "device_unauthorized",
    reason: "dev_test_required",
  };
  await h.reply(ready(1));
  expect(send()).toBeDisabled();
  type("first");
  expect(send()).toBeEnabled();
  await focus();
  const stale = h.views.length - 1;
  await act(async () => {
    advancePairingEpoch();
  });
  expect(editor()).toHaveValue("");
  type("second");
  tryBlocked();
  await h.reply(refused);
  await h.reply(ready(2), stale);
  expect(screen.getByTestId("agy-send-unavailable")).toHaveTextContent(/当前设备未获授权/);
  tryBlocked();
  await retry();
  tryBlocked();
  await h.reply(ready(3));
  expect(send()).toBeEnabled();
  await act(async () => {
    advancePairingEpoch();
  });
  expect(editor()).toHaveValue("");
  type("first again");
  tryBlocked();
  await h.reply(refused);
  tryBlocked();
  await retry();
  await h.reply(ready(4));
  expect(send()).toBeEnabled();
  await focus();
  await h.reply(403);
  expect(screen.queryByRole("textbox")).toBeNull();
  await focus();
  expect(screen.queryByRole("textbox")).toBeNull();
  expect(h.unexpected).toEqual([]);
});

it.each(["root_changed", "birth_changed", "no_declaration"])(
  "agy_r6_t08_05_live_refusal legacy %s without operation status or draft scope",
  async (code) => {
    const h = await paired();
    h.body.scoped = false;
    await h.show("A", 1);
    await h.reply(ready(1));
    type("original");
    expect(send()).toBeEnabled();
    await blur();
    expect(editor()).toHaveValue("original");
    tryBlocked();
    await focus();
    await h.reply(ready(2));
    expect(send()).toBeEnabled();
    if (code === "no_declaration") {
      h.body.declared = false;
      await h.show("A", 2);
    } else {
      await focus();
      await h.reply({ phase: "unknown", allowed: [], reason: code });
      expect.soft(reason()).toBe(code);
    }
    expect(editor()).toHaveValue("");
    type("weak");
    tryBlocked();
    await blur();
    expect(editor()).toHaveValue("weak");
    h.body.declared = true;
    await focus();
    await h.reply(ready(3));
    expect(editor()).toHaveValue("original");
    type("");
    fireEvent.click(screen.getByRole("button", { name: "取回本页草稿" }));
    expect(editor()).toHaveValue("weak");
    expect(h.unexpected).toEqual([]);
  }
);

async function diagnostics() {
  let copied = "";
  const old = Object.getOwnPropertyDescriptor(navigator, "clipboard");
  Object.defineProperty(navigator, "clipboard", {
    configurable: true,
    value: {
      writeText: async (value: string) => {
        copied = value;
      },
    },
  });
  try {
    const box = screen.getByTestId("agy-trace");
    if (!box.hasAttribute("open")) fireEvent.click(box.querySelector("summary")!);
    await act(async () => {
      fireEvent.click(within(box).getByRole("button"));
    });
    return JSON.parse(copied).events as {
      node: string;
      event: string;
      attempt: number;
      traceId: string;
      reason: string | null;
    }[];
  } finally {
    if (old) Object.defineProperty(navigator, "clipboard", old);
    else Reflect.deleteProperty(navigator, "clipboard");
  }
}

it.each([
  ["peer_unverified", "recheck", /证据不足/, /insufficient/i],
  ["window_not_connected", "setup", /未连接.*检查/, /not connected.*check/i],
  ["launch_unverified", "original_tool", /启动.*核实/, /launch.*verified/i],
  [
    "magpie_standalone",
    "original_tool",
    /Magpie.*未连接.*原终端.*草稿/,
    /Magpie.*original terminal.*draft/i,
  ],
] as const)(
  "agy_r6_t03_04_check_terminates static diagnosis %s",
  async (code, recovery, zh, en) => {
    const h = await paired();
    type("draft");
    await h.reply(denied(code, recovery));
    expect(reason()).toBe(code);
    expect(screen.getByTestId("agy-send-unavailable")).toHaveTextContent(zh);
    expect(i18n.t("mobile.antigravity.sendUnavailable." + code, { lng: "en" })).toMatch(en);
    const events = await diagnostics();
    expect(events).toContainEqual(
      expect.objectContaining({ node: "B3.05", event: "end", reason: code })
    );
    expect(editor()).toHaveValue("draft");
    tryBlocked();
    await retry();
    await h.reply(denied("sentinel_unknown"));
    expect(reason()).toBe("invalid_response");
    expect(document.body.textContent).not.toContain("sentinel_unknown");
    tryBlocked();
    expect(h.unexpected).toEqual([]);
  }
);

it("agy_r6_t03_04_check_terminates timeout presentation stays with original attempt after body refresh", async () => {
  const h = await paired();
  await h.reply(503);
  expect(reason()).toBe("unavailable");
  await tick(15000);
  await h.show("A", 1);
  await tick(8000);
  const events = await diagnostics();
  const timeout = events.find((e) => e.node === "B3.04" && e.event === "timeout")!;
  expect(events).toContainEqual(
    expect.objectContaining({
      node: "B3.05",
      event: "end",
      traceId: timeout.traceId,
      attempt: timeout.attempt,
      reason: "draft_only",
    })
  );
});

it("agy_r6_t03_04_check_terminates focus during hung visible recheck receives one fresh request at timeout", async () => {
  const h = await paired();
  await h.reply(ready(1));
  type("draft");
  await blur();
  await h.visibility(true);
  await h.visibility(false);
  expect(h.views).toHaveLength(2);
  h.hasFocus.mockReturnValue(true);
  await retry();
  expect(h.views).toHaveLength(2);
  await tick(8000);
  expect(h.views).toHaveLength(3);
  expect(send()).toBeDisabled();
  await h.reply(ready(3));
  expect(send()).toBeEnabled();
  await h.reply(denied("peer_unverified"), 1);
  expect(send()).toBeEnabled();
  expect(h.views).toHaveLength(3);
  expect(h.unexpected).toEqual([]);
});

it("agy_r6_t03_04_check_terminates duplicate visible does not cancel the only pending request", async () => {
  const h = await paired();
  await h.visibility(false);
  expect(h.views[0].signal?.aborted).toBe(false);
  await h.reply(denied("peer_unverified"), 0);
  expect(reason()).toBe("peer_unverified");
});

it("agy_r6_t03_04_check_terminates paused window explains how to regain focus", async () => {
  const h = await paired();
  await h.reply(ready(1));
  type("draft");
  await blur();
  expect(reason()).toBe("focus_required");
  await retry();
  await h.reply(ready(2));
  expect(reason()).toBe("focus_required");
  tryBlocked();
  expect(h.unexpected).toEqual([]);
});

it("agy_r6_t03_04_check_terminates manual retry correlates the new body, 503 and rendering under one number", async () => {
  const h = await paired();
  await h.reply(denied("peer_unverified"));
  await retry();
  await h.reply(503);
  expect(reason()).toBe("unavailable");
  const events = await diagnostics();
  const bodies = events.filter((e) => e.node === "B1.03" && e.event === "end");
  const last = bodies[bodies.length - 1];
  expect(last.traceId).not.toBe(bodies[0].traceId);
  const responses = events.filter((e) => e.node === "B3.04" && e.event === "end");
  expect(responses[1]).toMatchObject({ traceId: last.traceId, reason: "unavailable" });
  expect(events).toContainEqual(
    expect.objectContaining({
      node: "B3.05",
      event: "end",
      traceId: last.traceId,
      attempt: responses[1].attempt,
      reason: "draft_only",
    })
  );
});

it("agy_r6_t03_04_check_terminates hidden without blur needs fresh focus before write", async () => {
  const h = await paired();
  await h.reply(ready(1));
  type("draft");
  expect(send()).toBeEnabled();
  await h.visibility(true);
  tryBlocked();
  await h.visibility(false);
  await h.reply(ready(2));
  tryBlocked();
  await focus();
  await h.reply(ready(3));
  expect(send()).toBeEnabled();
  expect(h.unexpected).toEqual([]);
});

it.each(["peer_unverified", "window_not_connected", "launch_unverified", "magpie_standalone"])(
  "agy_r6_t03_04_check_terminates legacy window refusal %s remains specific and read-only",
  async (code) => {
    const h = await paired();
    type("draft");
    await h.reply({ phase: "unknown", allowed: [], reason: code, sendState: "window_unverified" });
    expect(reason()).toBe(code);
    tryBlocked();
    await retry();
    await h.reply({
      phase: "unknown",
      allowed: [],
      reason: "sentinel_unknown",
      sendState: "window_unverified",
    });
    expect(reason()).toBe("window_unverified");
    expect(document.body.textContent).not.toContain("sentinel_unknown");
    tryBlocked();
    expect(h.unexpected).toEqual([]);
  }
);

it.each(["remount", "hidden-focus"])(
  "trace14f1 hidden %s requires visible focus before adopting tickets",
  async (variant) => {
    const h = await paired();
    await h.reply(ready(1));
    type("A-only");
    await h.visibility(true);
    if (variant === "remount") await h.show("B");
    else await focus();
    expect(h.views).toHaveLength(1);
    await h.visibility(false);
    expect(h.views).toHaveLength(2);
    if (variant === "remount") {
      expect(editor()).toHaveValue("");
      type("B-only");
    }
    await h.reply(denied("peer_unverified"));
    expect(reason()).toBe("peer_unverified");
    await retry();
    await h.reply(ready(2));
    expect(send()).toBeDisabled();
    expect(reason()).toBe("focus_required");
    h.hasFocus.mockReturnValue(true);
    await focus();
    expect(send()).toBeDisabled();
    await h.reply(ready(3));
    expect(send()).toBeEnabled();
    expect(editor()).toHaveValue(variant === "remount" ? "B-only" : "A-only");
    expect(h.unexpected).toEqual([]);
  }
);
