// tests/resourceKindDialog.test.tsx — 资源大表弹窗（资源管理页 UI 改版 A2/A3/A4）
// 覆盖：类型预选（initialKind）/ tab 再切 + tab 计数与行数一致 / 卡片 search 过滤弹窗列表 /
// 弹窗内搜索框（F3）输入 → 行过滤与 tab 计数实时联动、清空即恢复 /
// 竖排「全部启用」双行按钮渲染（全部/启用、全启用态 全部/禁用）与点击触发
// handleToggleAll 的 invoke 序列（enable 方向逐工具直发；disable 方向先查类型再删链）/
// 弹窗关闭（X → onOpenChange(false)）
import { useState } from "react";
import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { ResourceKindDialog } from "@/components/resources/ResourceKindDialog";
import { RESOURCES, TOOLS } from "./fixtures/resourceView";

const { invokeMock } = vi.hoisted(() => ({ invokeMock: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeMock }));

// tests/setup.ts 未初始化 i18n，显式引入并固定中文（文案按 zh 断言）
import i18n from "@/i18n";

beforeAll(async () => {
  await i18n.changeLanguage("zh");
});

function renderDialog(props?: {
  initialKind?: "skill" | "mcp" | "plugin";
  search?: string;
  onSearchChange?: (search: string) => void;
  onOpenChange?: ReturnType<typeof vi.fn>;
}) {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  render(
    <QueryClientProvider client={queryClient}>
      <ResourceKindDialog
        open
        onOpenChange={props?.onOpenChange ?? vi.fn()}
        initialKind={props?.initialKind ?? "skill"}
        search={props?.search ?? ""}
        onSearchChange={props?.onSearchChange ?? vi.fn()}
      />
    </QueryClientProvider>
  );
}

/** 行定位：名字 span → 左列格 → 父级即行 div（行内含竖排钮与工具格） */
const rowOf = (name: string) => screen.getByText(name).closest("div")!.parentElement!;

beforeEach(() => {
  invokeMock.mockReset();
  invokeMock.mockImplementation(async (cmd: string) => {
    if (cmd === "list_enabled_tools") return TOOLS;
    if (cmd === "list_ssot_resources") return RESOURCES;
    if (cmd === "list_resource_bindings") return [];
    if (cmd === "list_tool_residents") return [];
    if (cmd === "check_skill_target_type") return "symlink";
    return [];
  });
});

describe("ResourceKindDialog（大表弹窗）", () => {
  it("类型预选：initialKind=mcp → 直接渲染 MCP 表（mcp-x 在、skill 行不在）", async () => {
    renderDialog({ initialKind: "mcp" });
    expect(await screen.findByText("mcp-x")).toBeInTheDocument();
    expect(screen.queryByText("alpha")).not.toBeInTheDocument();
    expect(screen.queryByText("beta")).not.toBeInTheDocument();
  });

  it("tab 再切：点 Skill tab → skill 表渲染且 tab 计数与行数一致", async () => {
    renderDialog({ initialKind: "mcp" });
    expect(await screen.findByText("mcp-x")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Skill (2)" }));
    expect(await screen.findByText("alpha")).toBeInTheDocument();
    expect(screen.getByText("beta")).toBeInTheDocument();
    expect(screen.queryByText("mcp-x")).not.toBeInTheDocument();
  });

  it("搜索过滤（卡片 search 提升传入）：alpha 命中 → tab 计数 Skill (1)、beta 不渲染", async () => {
    renderDialog({ search: "alpha" });
    expect(await screen.findByText("alpha")).toBeInTheDocument();
    expect(screen.queryByText("beta")).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Skill (1)" })).toBeInTheDocument();
  });

  it("弹窗内搜索框（F3）：输入 → 行过滤与 tab 计数实时联动；清空即恢复全量", async () => {
    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    // 有状态宿主：模拟 ResourceByKindView 的提升状态（value + onChange 闭环）
    function Host() {
      const [q, setQ] = useState("");
      return (
        <ResourceKindDialog
          open
          onOpenChange={vi.fn()}
          initialKind="skill"
          search={q}
          onSearchChange={setQ}
        />
      );
    }
    render(
      <QueryClientProvider client={queryClient}>
        <Host />
      </QueryClientProvider>
    );

    // 初始全量：tab 计数 2、两行都在
    await screen.findByText("beta");
    expect(screen.getByRole("button", { name: "Skill (2)" })).toBeInTheDocument();

    // 弹窗内输入（模态遮罩下的卡片框点不到，这枚是弹窗内唯一可编辑搜索框）
    const box = screen.getByPlaceholderText("搜索 skill...");
    fireEvent.change(box, { target: { value: "alpha" } });
    expect(screen.getByRole("button", { name: "Skill (1)" })).toBeInTheDocument();
    expect(screen.getByText("alpha")).toBeInTheDocument();
    expect(screen.queryByText("beta")).not.toBeInTheDocument();

    // 清空即恢复：命中行与计数一起回来
    fireEvent.change(box, { target: { value: "" } });
    expect(screen.getByRole("button", { name: "Skill (2)" })).toBeInTheDocument();
    expect(screen.getByText("beta")).toBeInTheDocument();
  });

  it("竖排全部启用钮（A4）：未全启用行 = 全部/启用 两行文本；点击 → 逐工具 enable 直发序列", async () => {
    renderDialog();
    await screen.findByText("beta");
    const row = rowOf("beta");
    const btn = within(row).getByRole("button", { name: "全部启用" });
    // 竖排双行文本：上行「全部」+ 下行「启用」
    expect(within(btn).getByText("全部")).toBeInTheDocument();
    expect(within(btn).getByText("启用")).toBeInTheDocument();
    fireEvent.click(btn);
    // beta 全未启用 → claude/codex 各一次 enable（camelCase 参数契约）
    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith("enable_skill_for_tool_cmd", {
        skillName: "beta",
        toolId: "claude",
      })
    );
    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith("enable_skill_for_tool_cmd", {
        skillName: "beta",
        toolId: "codex",
      })
    );
  });

  it("全启用态翻转：alpha 全启用 → 全部/禁用；点击 → 先查类型再逐工具删链", async () => {
    renderDialog();
    await screen.findByText("alpha");
    const row = rowOf("alpha");
    const btn = within(row).getByRole("button", { name: "全部禁用" });
    expect(within(btn).getByText("全部")).toBeInTheDocument();
    expect(within(btn).getByText("禁用")).toBeInTheDocument();
    fireEvent.click(btn);
    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith("disable_skill_for_tool", {
        toolId: "claude",
        skillName: "alpha",
      })
    );
    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith("disable_skill_for_tool", {
        toolId: "codex",
        skillName: "alpha",
      })
    );
    // disable 方向先过类型检查（symlink → 走删链而非跳过）
    expect(invokeMock).toHaveBeenCalledWith("check_skill_target_type", {
      toolId: "claude",
      skillName: "alpha",
    });
  });

  it("关闭：点 X → onOpenChange(false)", async () => {
    const onOpenChange = vi.fn();
    renderDialog({ onOpenChange });
    expect(await screen.findByText("alpha")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Close" }));
    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false));
  });

  it("Skill 矩阵 Antigravity 列：点击弹出作用域选择并走专用受管复制 IPC，不混入全部启用", async () => {
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "list_enabled_tools") {
        return [
          ...TOOLS,
          {
            id: "antigravity",
            label: "Antigravity",
            skillToggleSupported: false,
            mcpSupported: false,
            pluginSupported: false,
            appInstalled: true,
            cliInstalled: true,
            antigravitySkillWrite: true,
            antigravityMcpSupported: true,
          },
        ];
      }
      if (cmd === "list_ssot_resources") return RESOURCES;
      if (cmd === "list_resource_bindings") return [];
      if (cmd === "list_tool_residents") return [];
      if (cmd === "list_antigravity_resources") {
        return {
          sources: [
            {
              id: "skill-alpha",
              kind: "skill",
              name: "alpha",
              origin: "repo",
              scope: null,
              managed: false,
              conflict: false,
              revision: "rev-alpha",
            },
          ],
          appInstalled: true,
          cliInstalled: true,
          skillWrite: true,
          mcpWrite: true,
        };
      }
      if (cmd === "change_antigravity_skill") {
        return { synced: ["skill-alpha"], skipped: [], issues: [], cleanupWarnings: [] };
      }
      return [];
    });

    renderDialog();
    const cell = await screen.findByTestId("ag-matrix-cell-alpha");
    fireEvent.click(cell);

    const dialog = await screen.findByTestId("antigravity-matrix-scope-dialog");
    expect(within(dialog).getByText(/alpha/)).toBeInTheDocument();
    fireEvent.click(within(dialog).getByRole("button", { name: "App 与 CLI 共享" }));

    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith("change_antigravity_skill", {
        action: {
          op: "assign",
          id: "skill-alpha",
          revision: "rev-alpha",
          scope: "shared",
        },
      })
    );
    // 确认未对 antigravity 调通用软链 IPC
    expect(invokeMock).not.toHaveBeenCalledWith("enable_skill_for_tool_cmd", {
      skillName: "alpha",
      toolId: "antigravity",
    });
  });

  it("MCP tab Antigravity 入口：点击打开全局 MCP 弹窗并加载 list_antigravity_mcp", async () => {
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "list_enabled_tools") {
        return [
          ...TOOLS,
          {
            id: "antigravity",
            label: "Antigravity",
            skillToggleSupported: false,
            mcpSupported: false,
            pluginSupported: false,
            appInstalled: true,
            cliInstalled: true,
            antigravitySkillWrite: true,
            antigravityMcpSupported: true,
          },
        ];
      }
      if (cmd === "list_ssot_resources") return RESOURCES;
      if (cmd === "list_resource_bindings") return [];
      if (cmd === "list_tool_residents") return [];
      if (cmd === "list_antigravity_resources") {
        return {
          sources: [],
          appInstalled: true,
          cliInstalled: true,
          skillWrite: true,
          mcpWrite: true,
        };
      }
      if (cmd === "list_antigravity_mcp") {
        return {
          servers: {},
          revision: { pathKind: "global", sha256: "", exists: true },
          lockedByPreset: false,
          manualRecoveries: [],
        };
      }
      if (cmd === "list_antigravity_projects") return [];
      if (cmd === "check_antigravity_deployments") return [];
      if (cmd === "list_antigravity_mcp_manual_recoveries") return [];
      if (cmd === "list_antigravity_cleanup_warnings") return [];
      return [];
    });

    renderDialog({ initialKind: "mcp" });
    const trigger = await screen.findByTestId("ag-mcp-dialog-trigger");
    fireEvent.click(trigger);

    const mcpDialog = await screen.findByTestId("antigravity-kind-mcp-dialog");
    expect(within(mcpDialog).getByTestId("antigravity-mcp-panel")).toBeInTheDocument();
    await waitFor(() => expect(invokeMock).toHaveBeenCalledWith("list_antigravity_mcp"));
  });

  it("Antigravity 矩阵弹窗（Major 1）：源缺失或不可读时两个分配按钮禁用并显示提示", async () => {
    const agTool = {
      id: "antigravity",
      label: "Antigravity",
      skillToggleSupported: false,
      mcpSupported: false,
      pluginSupported: false,
      appInstalled: true,
      cliInstalled: true,
      antigravitySkillWrite: true,
      antigravityMcpSupported: true,
    };
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "list_enabled_tools") return [...TOOLS, agTool];
      if (cmd === "list_ssot_resources") return RESOURCES;
      if (cmd === "list_resource_bindings") return [];
      if (cmd === "list_tool_residents") return [];
      if (cmd === "list_antigravity_resources") {
        return {
          sources: [
            {
              id: "skill-alpha",
              kind: "skill",
              name: "alpha",
              origin: "repo",
              scope: null,
              managed: false,
              conflict: false,
              revision: "rev-alpha",
              sourceMissing: true,
            },
          ],
          appInstalled: true,
          cliInstalled: true,
          skillWrite: true,
          mcpWrite: true,
        };
      }
      return [];
    });

    renderDialog({ initialKind: "skill" });
    fireEvent.click(await screen.findByTestId("ag-matrix-cell-alpha"));

    const dialog = await screen.findByTestId("antigravity-matrix-scope-dialog");
    expect(within(dialog).getByRole("button", { name: "App 与 CLI 共享" })).toBeDisabled();
    expect(within(dialog).getByRole("button", { name: "仅 CLI" })).toBeDisabled();
    expect(within(dialog).getByText("源缺失，目标已保留")).toBeInTheDocument();
  });

  it("Antigravity 矩阵弹窗（Major 2）：deployMissing 时保留撤销分配按钮并可触发 disable", async () => {
    const agTool = {
      id: "antigravity",
      label: "Antigravity",
      skillToggleSupported: false,
      mcpSupported: false,
      pluginSupported: false,
      appInstalled: true,
      cliInstalled: true,
      antigravitySkillWrite: true,
      antigravityMcpSupported: true,
    };
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "list_enabled_tools") return [...TOOLS, agTool];
      if (cmd === "list_ssot_resources") return RESOURCES;
      if (cmd === "list_resource_bindings") return [];
      if (cmd === "list_tool_residents") return [];
      if (cmd === "list_antigravity_resources") {
        return {
          sources: [
            {
              id: "skill-alpha",
              kind: "skill",
              name: "alpha",
              origin: "repo",
              scope: "shared",
              managed: true,
              conflict: false,
              revision: "rev-alpha",
              deployMissing: true,
            },
          ],
          appInstalled: true,
          cliInstalled: true,
          skillWrite: true,
          mcpWrite: true,
        };
      }
      if (cmd === "change_antigravity_skill") return { synced: [], issues: [] };
      return [];
    });

    renderDialog({ initialKind: "skill" });
    fireEvent.click(await screen.findByTestId("ag-matrix-cell-alpha"));

    const dialog = await screen.findByTestId("antigravity-matrix-scope-dialog");
    const disableBtn = within(dialog).getByRole("button", { name: "撤销分配" });
    expect(disableBtn).toBeEnabled();
    fireEvent.click(disableBtn);

    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith("change_antigravity_skill", {
        action: {
          op: "disable",
          id: "skill-alpha",
          revision: "rev-alpha",
        },
      })
    );
  });

  it("全部启用/禁用判定（Minor 5）：enabledTools 含 antigravity 时按 tools 交集计数", async () => {
    const partialWithAg = {
      ...RESOURCES,
      skills: RESOURCES.skills.map((r) =>
        r.name === "beta" ? { ...r, enabledTools: [TOOLS[0].id, "antigravity"] } : r
      ),
    };
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "list_enabled_tools") return TOOLS;
      if (cmd === "list_ssot_resources") return partialWithAg;
      if (cmd === "list_resource_bindings") return [];
      if (cmd === "list_tool_residents") return [];
      return [];
    });

    renderDialog({ initialKind: "skill" });
    await screen.findByText("beta");
    const betaRow = rowOf("beta");
    // tools 有 2 个，beta 仅启用了 TOOLS[0].id + antigravity（交集为 1 ≠ 2），仍应显示「全部启用」
    expect(within(betaRow).getByRole("button", { name: "全部启用" })).toBeInTheDocument();
  });
});
