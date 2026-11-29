import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const { invokeMock } = vi.hoisted(() => ({ invokeMock: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeMock }));

import i18n from "@/i18n";
import RemoteAppearanceSection from "@/components/settings/RemoteAppearanceSection";

beforeEach(async () => {
  invokeMock.mockReset();
  invokeMock.mockImplementation(async (command: string) => {
    if (command === "get_setting") return null;
    return null;
  });
  await i18n.changeLanguage("zh");
});

afterEach(() => {
  cleanup();
});

describe("UI-C：桌面远程外观保存反馈", () => {
  it("失败可见并保留未保存修改；成功重试后才显示已下发", async () => {
    invokeMock.mockImplementation(async (command: string) => {
      if (command === "get_setting") return null;
      if (command === "set_setting") throw new Error("disk full");
      return null;
    });
    render(<RemoteAppearanceSection />);
    await screen.findByText("与已保存配置一致");
    fireEvent.click(screen.getByText("胶囊", { exact: true }));
    fireEvent.click(screen.getByRole("button", { name: "保存并下发", exact: true }));

    const error = await screen.findByTestId("remote-appearance-save-error");
    expect(error.getAttribute("role")).toBe("alert");
    expect(error.textContent).toContain("disk full");
    expect(screen.getByText("● 有未保存的更改")).toBeTruthy();
    expect(screen.queryByText("✓ 已保存并下发")).toBeNull();

    invokeMock.mockImplementation(async (command: string) => {
      if (command === "get_setting") return null;
      if (command === "set_setting") return null;
      return null;
    });
    fireEvent.click(screen.getByRole("button", { name: "保存并下发", exact: true }));
    await screen.findByText("✓ 已保存并下发");
    expect(screen.queryByTestId("remote-appearance-save-error")).toBeNull();
    await waitFor(() =>
      expect(invokeMock.mock.calls.filter(([cmd]) => cmd === "set_setting")).toHaveLength(2)
    );
  });

  it("初始慢读取不得覆盖用户已编辑或已提交的草稿", async () => {
    let resolveInitial!: (value: null) => void;
    const initial = new Promise<null>((resolve) => {
      resolveInitial = resolve;
    });
    invokeMock.mockImplementation(async (command: string) => {
      if (command === "get_setting") return initial;
      if (command === "set_setting") throw new Error("disk full");
      return null;
    });
    render(<RemoteAppearanceSection />);
    fireEvent.click(screen.getByText("胶囊", { exact: true }));
    fireEvent.click(screen.getByRole("button", { name: "保存并下发", exact: true }));
    await screen.findByTestId("remote-appearance-save-error");
    resolveInitial(null);
    await screen.findByText("● 有未保存的更改");
    expect(screen.getByRole("button", { name: "胶囊22px" }).className).toContain("bg-primary/5");
    expect(screen.getByRole("button", { name: "标准12px" }).className).not.toContain(
      "bg-primary/5"
    );
    expect(screen.getByTestId("remote-appearance-save-error").textContent).toContain("disk full");
  });
});
