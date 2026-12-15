import { beforeEach, afterEach, describe, expect, it, vi } from "vitest";
import {
  DEFAULT_TEST_HOST_ID,
  installConfirmedTarget,
  resetConfirmedTarget,
} from "./support/confirmedTarget";
beforeEach(() => installConfirmedTarget({ sessions: [["session-1", "codex"]] }));
afterEach(() => resetConfirmedTarget());

import { fetchSessionModeMenu, sessionModeMenuOpen, sessionModeMenuPick } from "@/mobile/api";

const endpoint = "/m/api/v1/session-mode/menu";
const sessionId = "session-1";
const options = [{ number: 1, label: "Full Access", highlighted: false }];
const json = (value: unknown) => new Response(JSON.stringify(value), { status: 200 });

// 新契约的第三参数尚未声明时，仍可运行测试来验证实际请求。
const pickWithIdentity = sessionModeMenuPick as (
  sessionId: string,
  number: number,
  screenIdentity?: string
) => ReturnType<typeof sessionModeMenuPick>;

afterEach(() => vi.unstubAllGlobals());

describe("session mode menu API contract", () => {
  it.each([
    { name: "GET", read: fetchSessionModeMenu },
    { name: "open", read: sessionModeMenuOpen },
  ])("passes the screen identity from $name unchanged to pick", async ({ read }) => {
    const screenIdentity = "screen:confirm/opaque+value=1";
    const fetchMock = vi
      .fn()
      .mockResolvedValueOnce(json({ status: "menu", options, screenIdentity }))
      .mockResolvedValueOnce(json({ status: "done", verified: true }));
    vi.stubGlobal("fetch", fetchMock);

    const menu = await read(sessionId);
    expect(menu).toMatchObject({ status: "menu", screenIdentity });
    await pickWithIdentity(sessionId, 1, (menu as { screenIdentity: string }).screenIdentity);

    expect(fetchMock.mock.calls[1][0]).toBe(endpoint);
    expect(JSON.parse(fetchMock.mock.calls[1][1].body)).toEqual({
      sessionId,
      expectedHostId: DEFAULT_TEST_HOST_ID,
      agentType: "codex",
      action: "pick",
      number: 1,
      screenIdentity,
    });
  });

  it.each([
    { name: "GET", read: fetchSessionModeMenu },
    { name: "open", read: sessionModeMenuOpen },
  ])("keeps the legacy pick request shape when $name omits identity", async ({ read }) => {
    const fetchMock = vi
      .fn()
      .mockResolvedValueOnce(json({ status: "menu", options }))
      .mockResolvedValueOnce(json({ status: "done", verified: true }));
    vi.stubGlobal("fetch", fetchMock);

    const menu = await read(sessionId);
    expect(menu).not.toHaveProperty("screenIdentity");
    await sessionModeMenuPick(sessionId, 1);

    expect(JSON.parse(fetchMock.mock.calls[1][1].body)).toEqual({
      sessionId,
      expectedHostId: DEFAULT_TEST_HOST_ID,
      agentType: "codex",
      action: "pick",
      number: 1,
    });
  });

  it("preserves the explicit missing-identity error from a confirmation pick", async () => {
    const error = "确认阶段缺少屏幕身份，请重新读取菜单后重试";
    const fetchMock = vi
      .fn()
      .mockResolvedValueOnce(json({ status: "confirm", options }))
      .mockResolvedValueOnce(json({ status: "failed", error }));
    vi.stubGlobal("fetch", fetchMock);

    await expect(fetchSessionModeMenu(sessionId)).resolves.toMatchObject({ status: "confirm" });
    await expect(sessionModeMenuPick(sessionId, 1)).resolves.toEqual({ status: "failed", error });
  });
});
