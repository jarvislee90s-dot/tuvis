import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import SessionDetail from "@/mobile/SessionDetail";
import type { Session } from "@/types/session";

const hostId = "same-app-host";
const officialUrl = "https://antigravity.google.com/r/demo";
const key = `tuvis.agy.official.${hostId}`;
const button = { name: /打开官方实例|Open official instance/ };

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  sessionStorage.removeItem(key);
});

function app(id: string, pid?: number) {
  const session = { id, agentType: "antigravity", form: "app", status: "idle", pid } as Session;
  return (
    <SessionDetail
      session={session}
      expectedHostId={hostId}
      windowDetached={pid === undefined}
      onBack={() => {}}
    />
  );
}

function readOnly() {
  expect(screen.queryByRole("textbox")).toBeNull();
  expect(document.querySelector('input[type="file"]')).toBeNull();
}

it.each(["removed", "revoked"])(
  "agy_r6_t08_04_app_link 同主机换进程与会话、无活体重开只手动跳转，%s 后清除",
  async (end) => {
    let invalid = false;
    const requests: URL[] = [];
    const fetch = vi.fn(async (input: string, _init?: RequestInit) => {
      const url = new URL(input, location.origin);
      if (url.pathname.endsWith("/channel")) return Response.json({ via: "lan", limited: false });
      requests.push(url);
      if (url.pathname.endsWith("/antigravity/official")) {
        if (!invalid) return Response.json({ hostId, officialUrl });
        return end === "removed" ? Response.json({ hostId }) : new Response(null, { status: 403 });
      }
      const sessionId = url.searchParams.get("session_id");
      return Response.json({
        hostId,
        antigravity: {
          sessionId,
          form: "app",
          officialUrl,
          reason: "recorded",
          capabilities: { read: true, send: true, upload: true },
        },
        messages: [
          { seq: 1, role: "assistant", kind: "assistant", content: `body-${sessionId}`, ts: null },
        ],
        truncated: false,
      });
    });
    vi.stubGlobal("fetch", fetch);
    const open = vi.spyOn(window, "open").mockImplementation(
      () =>
        ({
          document: document.implementation.createHTMLDocument(),
          close: vi.fn(),
        }) as unknown as Window
    );
    const targets: string[] = [];
    vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(function (
      this: HTMLAnchorElement
    ) {
      targets.push(this.href);
    });
    const page = render(app("first", 1));
    await screen.findByText("body-first");
    expect(screen.getByRole("button", button)).toBeVisible();
    readOnly();
    page.rerender(app("first", 2));
    expect(screen.getByRole("button", button)).toBeVisible();
    await screen.findByText("body-first");
    readOnly();
    page.rerender(app("second", 2));
    expect(screen.getByRole("button", button)).toBeVisible();
    await screen.findByText("body-second");
    readOnly();
    expect(open).not.toHaveBeenCalled();
    const beforeClick = requests.length;
    fireEvent.click(screen.getByRole("button", button));
    await waitFor(() => expect(targets).toEqual([officialUrl]));
    expect(requests).toHaveLength(beforeClick + 1);
    expect(requests.at(-1)?.searchParams.get("session_id")).toBe("second");
    page.unmount();

    // 丢弃页面缓存，验证无活体时能重新读回主机保存的地址。
    sessionStorage.removeItem(key);
    render(app("closed"));
    const link = await screen.findByRole("button", button);
    readOnly();
    expect(open).toHaveBeenCalledTimes(1);
    const prior = requests.length;
    fireEvent.click(link);
    await waitFor(() => expect(targets).toEqual([officialUrl, officialUrl]));
    expect(requests).toHaveLength(prior + 1);
    expect(requests.at(-1)?.pathname).toMatch(/\/antigravity\/official$/);
    invalid = true;
    await act(async () => {
      fireEvent.focus(window);
    });
    expect(screen.queryByRole("button", button)).toBeNull();
    expect(sessionStorage.getItem(key)).toBeNull();
    readOnly();
    expect(open).toHaveBeenCalledTimes(2);
    expect(targets).toEqual([officialUrl, officialUrl]);
    for (const url of requests) {
      expect(url.searchParams.get("expected_host_id")).toBe(hostId);
      expect(url.pathname).toMatch(/\/(session-messages\/guarded|antigravity\/official)$/);
    }
    for (const [, init] of fetch.mock.calls) expect(init?.method ?? "GET").toBe("GET");
  }
);
