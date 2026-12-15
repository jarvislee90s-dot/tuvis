import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";

// 只测「程序定位」小节的桌面契约：数据来自 Tauri 命令、文件选择器不真开。
// 全局 setup.ts 已替身 @tauri-apps/api/core，但本文件需要按命令分路断言的
// 可控假体，故文件级再替身（与 tests/settings/OpenCodeNativeSection.test.tsx 同式）。
const { invoke, openDialog } = vi.hoisted(() => ({
  invoke: vi.fn(),
  openDialog: vi.fn(),
}));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: openDialog }));

import i18n from "@/i18n";
import { ToolProgramSection, type ToolProgramView } from "@/components/settings/ToolProgramSection";
import { pinZhNavigator } from "../mobile/pinZhNavigator";

// 断言走 i18n.t 现取文案（语言无关），pin zh 只为让失败输出稳定可读。
const t = (key: string) => i18n.t(`settings.tools.program.${key}`);

const AUTO_PATH =
  "C:\\Users\\tester\\AppData\\Roaming\\npm\\node_modules\\@opencode\\cli\\bin\\opencode.exe";
const PICKED_PATH = "D:\\tools\\opencode\\opencode.exe";

function autoView(overrides: Partial<ToolProgramView> = {}): ToolProgramView {
  return {
    toolId: "opencode",
    resolved: true,
    source: "path",
    launchEntry: AUTO_PATH,
    binary: AUTO_PATH,
    wrapper: false,
    version: "2.4.3",
    explicitPath: null,
    error: null,
    ...overrides,
  };
}

function unresolvedView(overrides: Partial<ToolProgramView> = {}): ToolProgramView {
  return {
    toolId: "opencode",
    resolved: false,
    source: null,
    launchEntry: null,
    binary: null,
    wrapper: false,
    version: null,
    explicitPath: AUTO_PATH,
    error: { code: "CLI_OVERRIDE_INVALID", message: "手选路径包含无法安全传给终端的字符 '%'" },
    ...overrides,
  };
}

let unpinZh: () => void;

beforeAll(async () => {
  unpinZh = await pinZhNavigator();
});

afterAll(() => {
  unpinZh();
});

beforeEach(() => {
  invoke.mockReset();
  openDialog.mockReset();
});

afterEach(() => {
  cleanup();
});

describe("ToolProgramSection 自动定位呈现", () => {
  it("挂载即读 get_tool_program（不探测版本）：呈现绝对入口与来源，并标「已定位」", async () => {
    // 挂载只做路径解析：后端不带版本（version = null），版本留给「刷新」按钮。
    invoke.mockResolvedValue(autoView({ version: null }));
    render(<ToolProgramSection toolId="opencode" />);

    expect(await screen.findByTestId("tool-program-path-opencode")).toHaveTextContent(AUTO_PATH);
    expect(screen.getByTestId("tool-program-opencode")).toHaveTextContent(t("ready"));
    expect(screen.getByTestId("tool-program-opencode")).toHaveTextContent(t("sourcePath"));
    expect(screen.getByTestId("tool-program-opencode")).toHaveTextContent(t("versionUnknown"));
    expect(invoke).toHaveBeenCalledWith("get_tool_program", {
      toolId: "opencode",
      probeVersion: false,
    });
    // 自动模式下没有显式路径：不出现「清除（改为自动）」出路
    expect(screen.queryByRole("button", { name: t("clear") })).toBeNull();
  });

  it("点刷新才探测版本：probeVersion=true 并显示探测到的版本", async () => {
    invoke.mockImplementation(async (_command, args) => {
      const { probeVersion } = args as { probeVersion: boolean };
      return autoView({ version: probeVersion ? "2.4.3" : null });
    });
    render(<ToolProgramSection toolId="opencode" />);

    await screen.findByTestId("tool-program-path-opencode");
    expect(screen.getByTestId("tool-program-opencode")).toHaveTextContent(t("versionUnknown"));

    fireEvent.click(screen.getByRole("button", { name: t("refresh") }));

    await waitFor(() =>
      expect(screen.getByTestId("tool-program-opencode")).toHaveTextContent("2.4.3")
    );
    expect(invoke).toHaveBeenLastCalledWith("get_tool_program", {
      toolId: "opencode",
      probeVersion: true,
    });
  });

  it("version=null 如实显示「未知」，不得据此声称缺少版本信息以外的结论", async () => {
    invoke.mockResolvedValue(autoView({ version: null }));
    render(<ToolProgramSection toolId="opencode" />);

    await screen.findByTestId("tool-program-path-opencode");
    expect(screen.getByTestId("tool-program-opencode")).toHaveTextContent(t("versionUnknown"));
  });

  it("包装器来源如实标注（wrapper=true）", async () => {
    invoke.mockResolvedValue(
      autoView({
        source: "knownPath",
        launchEntry: "C:\\npm\\claude.cmd",
        binary: "C:\\npm\\claude.cmd",
        wrapper: true,
      })
    );
    render(<ToolProgramSection toolId="claude" />);

    await screen.findByTestId("tool-program-path-claude");
    expect(screen.getByTestId("tool-program-claude")).toHaveTextContent(t("wrapperNote"));
    expect(screen.getByTestId("tool-program-claude")).toHaveTextContent(t("sourceKnown"));
  });
});

describe("ToolProgramSection 文件选择与恢复自动", () => {
  it("选择文件 → set_tool_program 传绝对路径 → 重新读取并显示手动来源", async () => {
    let explicit: string | null = null;
    invoke.mockImplementation(async (command, args) => {
      if (command === "set_tool_program") {
        explicit = (args as { path: string | null }).path;
        return null;
      }
      if (command === "get_tool_program") {
        return explicit
          ? autoView({
              source: "explicitSetting",
              launchEntry: explicit,
              binary: explicit,
              explicitPath: explicit,
            })
          : autoView();
      }
      throw new Error(`unexpected command ${String(command)}`);
    });
    openDialog.mockResolvedValue(PICKED_PATH);
    render(<ToolProgramSection toolId="opencode" />);

    await screen.findByTestId("tool-program-path-opencode");
    fireEvent.click(screen.getByRole("button", { name: t("choose") }));

    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith("set_tool_program", {
        toolId: "opencode",
        path: PICKED_PATH,
      })
    );
    // 写后必须重读（显示权威结果是后端解析，不是本地乐观值）
    await waitFor(() =>
      expect(screen.getByTestId("tool-program-path-opencode")).toHaveTextContent(PICKED_PATH)
    );
    expect(screen.getByTestId("tool-program-opencode")).toHaveTextContent(t("sourceExplicit"));
    expect(invoke.mock.calls.filter(([command]) => command === "get_tool_program")).toHaveLength(2);
    // 有显式路径后才出现恢复自动的出口
    expect(screen.getByRole("button", { name: t("clear") })).toBeInTheDocument();
  });

  it("文件选择取消 → 不写设置、不重读、无错误", async () => {
    invoke.mockResolvedValue(autoView());
    openDialog.mockResolvedValue(null);
    render(<ToolProgramSection toolId="opencode" />);

    await screen.findByTestId("tool-program-path-opencode");
    invoke.mockClear();
    fireEvent.click(screen.getByRole("button", { name: t("choose") }));

    await waitFor(() => expect(openDialog).toHaveBeenCalledTimes(1));
    expect(invoke).not.toHaveBeenCalled();
  });

  it("恢复自动 → set_tool_program 传 null → 重读回到自动解析结果", async () => {
    let explicit: string | null = PICKED_PATH;
    invoke.mockImplementation(async (command, args) => {
      if (command === "set_tool_program") {
        explicit = (args as { path: string | null }).path;
        return null;
      }
      if (command === "get_tool_program") {
        return explicit
          ? autoView({
              source: "explicitSetting",
              launchEntry: explicit,
              binary: explicit,
              explicitPath: explicit,
            })
          : autoView({ source: "knownPath" });
      }
      throw new Error(`unexpected command ${String(command)}`);
    });
    render(<ToolProgramSection toolId="opencode" />);

    await screen.findByTestId("tool-program-path-opencode");
    expect(screen.getByTestId("tool-program-path-opencode")).toHaveTextContent(PICKED_PATH);

    fireEvent.click(screen.getByRole("button", { name: t("clear") }));

    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith("set_tool_program", {
        toolId: "opencode",
        path: null,
      })
    );
    await waitFor(() =>
      expect(screen.getByTestId("tool-program-path-opencode")).toHaveTextContent(AUTO_PATH)
    );
    expect(screen.getByTestId("tool-program-opencode")).toHaveTextContent(t("sourceKnown"));
    expect(screen.queryByRole("button", { name: t("clear") })).toBeNull();
  });

  it("显式路径失效 → 显示后端错误、标「未定位」，不呈现入口/版本也不假称可启动", async () => {
    invoke.mockResolvedValue(unresolvedView());
    render(<ToolProgramSection toolId="opencode" />);

    expect(await screen.findByTestId("tool-program-error-opencode")).toHaveTextContent(
      "手选路径包含无法安全传给终端的字符"
    );
    // 未定位徽标 + 错误正文；不渲染成功面（入口/版本/已定位）
    expect(screen.getByTestId("tool-program-opencode")).toHaveTextContent(t("notResolved"));
    expect(screen.getByTestId("tool-program-opencode")).not.toHaveTextContent(t("ready"));
    expect(screen.queryByTestId("tool-program-path-opencode")).toBeNull();
    expect(screen.getByTestId("tool-program-opencode")).not.toHaveTextContent(t("version"));
    // 失败仍保留显式路径 → 用户可重新选择或恢复自动
    expect(screen.getByRole("button", { name: t("choose") })).toBeEnabled();
    expect(screen.getByRole("button", { name: t("clear") })).toBeInTheDocument();
  });
});
