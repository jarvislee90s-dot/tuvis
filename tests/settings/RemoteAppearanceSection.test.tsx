import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const { invokeMock } = vi.hoisted(() => ({ invokeMock: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeMock }));

import i18n from "@/i18n";
import RemoteAppearanceSection from "@/components/settings/RemoteAppearanceSection";

beforeEach(async () => {
  invokeMock.mockReset();
  invokeMock.mockResolvedValue(null);
  await i18n.changeLanguage("zh");
});

afterEach(() => {
  cleanup();
});

// 2026-12-02 UI-1：spec §11.1 定「网页／PWA 是远程皮肤唯一编辑入口」，桌面远程端
// 外观卡从「编辑 + 保存并下发」改为指引卡。本套用例锁新边界：
// - 桌面不得再改写 remote_ui_config（旧配置只作网页首次初值）；
// - 不得暴露任何皮肤编辑/保存入口；
// - 本机主题由「外观与皮肤」卡管理，不在本卡职责内。
describe("UI-1 桌面远程端外观：只读指引（网页唯一编辑）", () => {
  it("不发起任何 get_setting / set_setting：旧 KV 只作网页首次初值", async () => {
    render(<RemoteAppearanceSection />);
    expect(await screen.findByText("远程端皮肤在网页／PWA 中编辑")).toBeTruthy();
    expect(invokeMock).not.toHaveBeenCalled();
  });

  it("不再暴露编辑控件与「保存并下发」入口", async () => {
    render(<RemoteAppearanceSection />);
    await screen.findByText("远程端皮肤在网页／PWA 中编辑");
    expect(screen.queryByRole("button", { name: "保存并下发", exact: true })).toBeNull();
    expect(screen.queryByText("● 有未保存的更改")).toBeNull();
    expect(screen.queryByTestId("remote-appearance-save-error")).toBeNull();
    expect(screen.queryByText("暖白纸感")).toBeNull();
  });

  it("明示改在已配对网页编辑，且指向桌面本机主题的位置", async () => {
    render(<RemoteAppearanceSection />);
    const body = await screen.findByText(/昼夜底色、字体风格、卡片圆角和品牌点缀/);
    expect(body.textContent).toContain("已配对的网页／PWA");
    expect(body.textContent).toContain("不会反过来改写本机");
    expect(body.textContent).toContain("外观与皮肤");
  });
});
