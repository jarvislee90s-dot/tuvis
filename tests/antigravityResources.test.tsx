// tests/antigravityResources.test.tsx — Antigravity P1 返工（R5）资源交互闭环
import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/i18n";
import { AntigravityResources, ScopePicker } from "@/components/resources/AntigravityResources";
import {
  getAntigravityMcpRecoveries,
  refreshAntigravityMcpRecoveries,
  resetAntigravityMcpRecoveriesForTest,
  setAntigravityMcpRecoveriesFromBackend,
} from "@/lib/antigravityRecovery";
import type { AntigravityMcpFile, AntigravityResources as AgPayload } from "@/types/antigravity";

const { invokeMock } = vi.hoisted(() => ({
  invokeMock: vi.fn(),
}));
vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeMock }));

beforeAll(async () => {
  await i18n.changeLanguage("zh");
});

const base: AgPayload = {
  appInstalled: true,
  cliInstalled: false,
  skillWrite: true,
  mcpWrite: true,
  sources: [
    {
      id: "skill-a",
      kind: "skill",
      name: "pkg-a",
      origin: "repo",
      scope: "shared",
      managed: true,
      conflict: false,
      revision: "rev-1",
      reloadRequired: true,
    },
    {
      id: "skill-new",
      kind: "skill",
      name: "pkg-new",
      origin: "repo",
      scope: null,
      managed: false,
      conflict: false,
      revision: "rev-new",
    },
    {
      id: "ag-entry:1",
      kind: "skill",
      name: "native-a",
      origin: "project",
      scope: null,
      managed: false,
      conflict: true,
      revision: "rev-2",
    },
    {
      id: "mcp-a",
      kind: "mcp",
      name: "mcp-a",
      origin: "global-mcp",
      scope: null,
      managed: false,
      conflict: false,
      revision: "rev-3",
    },
    {
      id: "rule-1",
      kind: "rule",
      name: "rule-1",
      origin: "global",
      scope: null,
      managed: false,
      conflict: false,
      revision: "rev-4",
    },
  ],
};

const mcpDefault: AntigravityMcpFile = {
  servers: {
    "local-example": {
      transport: "stdio",
      configured: true,
      enabled: false,
      disabled: true,
      connected: null,
      connection: "unknown",
      command: "example-mcp",
      args: [],
      cwd: null,
      serverUrl: null,
      url: null,
      env: { API_KEY: "__TU_ANTIGRAVITY_REDACTED__" },
      headers: {},
      hasOAuth: false,
    },
  },
  revision: { pathKind: "global", sha256: "r1", exists: true },
};

function mockInvokes(
  payload: AgPayload = base,
  mcp: AntigravityMcpFile = mcpDefault,
  opts: { projects?: unknown[]; onSkill?: () => Promise<unknown> } = {}
) {
  invokeMock.mockImplementation(async (cmd: string) => {
    if (cmd === "list_antigravity_projects") return opts.projects ?? [];
    if (cmd === "select_antigravity_project")
      return {
        id: "proj-2",
        path: "/tmp/proj-two",
        name: "proj-two",
        selectedAt: "now",
      };
    if (cmd === "list_antigravity_resources") return payload;
    if (cmd === "list_antigravity_mcp") return mcp;
    if (cmd === "change_antigravity_skill")
      return opts.onSkill ? await opts.onSkill() : { synced: [], issues: [] };
    if (cmd === "change_antigravity_mcp") return { pathKind: "global", sha256: "r2", exists: true };
    return [];
  });
}

beforeEach(() => {
  invokeMock.mockReset();
  resetAntigravityMcpRecoveriesForTest();
  void i18n.changeLanguage("zh");
});

describe("ScopePicker", () => {
  it("关闭写入时按钮禁用、只提供共享与仅 CLI、无仅 App", () => {
    const choose = vi.fn();
    render(<ScopePicker canWrite={false} onChoose={choose} />);
    expect(screen.getByRole("button", { name: "仅 CLI" })).toBeDisabled();
    expect(screen.queryByRole("button", { name: "仅 App" })).toBeNull();
    expect(screen.getByRole("button", { name: "App 与 CLI 共享" })).toBeDisabled();
    expect(choose).not.toHaveBeenCalled();
  });

  it("可写时两按钮可用且回调准确", () => {
    const choose = vi.fn();
    render(<ScopePicker canWrite onChoose={choose} />);
    fireEvent.click(screen.getByRole("button", { name: "App 与 CLI 共享" }));
    fireEvent.click(screen.getByRole("button", { name: "仅 CLI" }));
    expect(choose).toHaveBeenNthCalledWith(1, "shared");
    expect(choose).toHaveBeenNthCalledWith(2, "cliOnly");
  });
});

describe("AntigravityResources R5", () => {
  it("仅 App / 仅 CLI 独立显示，来源冲突与只读项如实区分", async () => {
    mockInvokes();
    render(<AntigravityResources />);
    expect(await screen.findByText("pkg-a")).toBeInTheDocument();
    expect(screen.getByText(/App: 已安装/)).toBeInTheDocument();
    expect(screen.getByText(/CLI: 未安装/)).toBeInTheDocument();
    expect(screen.getByText("来源冲突")).toBeInTheDocument();
    expect(screen.getByText("rule-1")).toBeInTheDocument();
    expect(screen.getByText("只读")).toBeInTheDocument();
  });

  it("关闭写入时隐藏技能写入口并展示说明", async () => {
    mockInvokes({ ...base, skillWrite: false, mcpWrite: true });
    render(<AntigravityResources />);
    expect(await screen.findByText(/当前平台 Skill 写入尚未开放/)).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "同步" })).not.toBeInTheDocument();
    expect(screen.getAllByRole("button", { name: "App 与 CLI 共享" })[0]).toBeDisabled();
  });

  it("共享分配需二次确认：取消零 IPC；确认后只提交一次且进行中禁用重复点击", async () => {
    let resolveSkill: ((v: unknown) => void) | null = null;
    mockInvokes(base, mcpDefault, {
      onSkill: () =>
        new Promise((resolve) => {
          resolveSkill = resolve;
        }),
    });
    render(<AntigravityResources />);
    expect(await screen.findByText("pkg-new")).toBeInTheDocument();
    const row = screen.getByText("pkg-new").closest("div")!;
    const sharedBtn = within(row).getByRole("button", { name: "App 与 CLI 共享" });
    fireEvent.click(sharedBtn);
    // 确认弹窗出现，尚未发送 IPC
    expect(await screen.findByText("确认分配 Skill")).toBeInTheDocument();
    expect(invokeMock).not.toHaveBeenCalledWith("change_antigravity_skill", expect.anything());
    // 取消：零 IPC
    fireEvent.click(screen.getByRole("button", { name: "取消" }));
    await waitFor(() => expect(screen.queryByText("确认分配 Skill")).not.toBeInTheDocument());
    expect(invokeMock).not.toHaveBeenCalledWith("change_antigravity_skill", expect.anything());
    // 再次打开并确认
    fireEvent.click(sharedBtn);
    expect(await screen.findByText("确认分配 Skill")).toBeInTheDocument();
    const confirm = screen.getAllByRole("button", { name: "确定" }).at(-1)!;
    fireEvent.click(confirm);
    fireEvent.click(confirm);
    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith("change_antigravity_skill", {
        action: { op: "assign", id: "skill-new", revision: "rev-new", scope: "shared" },
      })
    );
    const calls = invokeMock.mock.calls.filter(([cmd]) => cmd === "change_antigravity_skill");
    expect(calls).toHaveLength(1);
    resolveSkill!({ synced: ["skill-new"], issues: [] });
    await waitFor(() => expect(screen.queryByText("确认分配 Skill")).not.toBeInTheDocument());
  });

  it("跨作用域迁移确认展示当前范围、目标范围与影响宿主", async () => {
    mockInvokes();
    render(<AntigravityResources />);
    expect(await screen.findByText("pkg-a")).toBeInTheDocument();
    const row = screen.getByText("pkg-a").closest("div")!;
    fireEvent.click(within(row).getByRole("button", { name: "仅 CLI" }));
    expect(await screen.findByText("确认迁移 Skill 作用域")).toBeInTheDocument();
    expect(screen.getByText(/当前作用域: App 与 CLI 共享/)).toBeInTheDocument();
    expect(screen.getByText(/目标作用域: 仅 CLI/)).toBeInTheDocument();
    expect(
      screen.getByText(/影响宿主: App 将失去该共享副本；CLI 改用仅 CLI 副本/)
    ).toBeInTheDocument();
    expect(screen.getByText(/确认后将迁移受管副本/)).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "取消" }));
    await waitFor(() =>
      expect(screen.queryByText("确认迁移 Skill 作用域")).not.toBeInTheDocument()
    );
    expect(invokeMock).not.toHaveBeenCalledWith("change_antigravity_skill", expect.anything());
  });

  it("仅 CLI 迁移到共享确认展示 App 新增访问与 CLI 共享影响", async () => {
    mockInvokes({
      ...base,
      sources: [{ ...base.sources[0], scope: "cliOnly" }],
    });
    render(<AntigravityResources />);
    expect(await screen.findByText("pkg-a")).toBeInTheDocument();
    const row = screen.getByText("pkg-a").closest("div")!;
    fireEvent.click(within(row).getByRole("button", { name: "App 与 CLI 共享" }));
    expect(await screen.findByText("确认迁移 Skill 作用域")).toBeInTheDocument();
    expect(screen.getByText(/当前作用域: 仅 CLI/)).toBeInTheDocument();
    expect(screen.getByText(/目标作用域: App 与 CLI 共享/)).toBeInTheDocument();
    expect(
      screen.getByText(/影响宿主: App 将新增可访问共享副本；CLI 改用共享副本/)
    ).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "取消" }));
  });

  it("外改资源仅展示安全提示和重新检查，不提供同步/强制覆盖入口", async () => {
    mockInvokes({
      ...base,
      sources: [
        {
          ...base.sources[0],
          externalModified: true,
          pendingSync: true,
          conflict: true,
        },
      ],
    });
    render(<AntigravityResources />);
    expect(await screen.findByText("pkg-a")).toBeInTheDocument();
    expect(screen.getByText("已外改")).toBeInTheDocument();
    expect(screen.getByText("双方冲突")).toBeInTheDocument();
    expect(screen.getByText("待同步")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "重新检查" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "同步" })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "撤销分配" })).not.toBeInTheDocument();
    const row = screen.getByText("pkg-a").closest("div")!;
    expect(within(row).queryByRole("button", { name: "App 与 CLI 共享" })).toBeNull();
    expect(within(row).queryByRole("button", { name: "仅 CLI" })).toBeNull();
  });

  it("部署缺失仅保留显式同步并隐藏分配迁移入口", async () => {
    mockInvokes({
      ...base,
      sources: [{ ...base.sources[0], deployMissing: true }],
    });
    render(<AntigravityResources />);
    expect(await screen.findByText("pkg-a")).toBeInTheDocument();
    expect(screen.getByText("部署缺失")).toBeInTheDocument();
    const row = screen.getByText("pkg-a").closest("div")!;
    expect(within(row).getByRole("button", { name: "同步" })).toBeInTheDocument();
    expect(within(row).queryByRole("button", { name: "App 与 CLI 共享" })).toBeNull();
    expect(within(row).queryByRole("button", { name: "仅 CLI" })).toBeNull();
  });

  it("MCP 字段级编辑只提交修改字段（保留 env 占位不写回），并标记配置/启用/连接未知", async () => {
    mockInvokes();
    render(<AntigravityResources />);
    expect(await screen.findByText("local-example")).toBeInTheDocument();
    expect(screen.getByText("已配置")).toBeInTheDocument();
    expect(screen.getByText("已禁用")).toBeInTheDocument();
    expect(screen.getByText("连接状态未知")).toBeInTheDocument();
    expect(screen.queryByText("API_KEY=secret")).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "编辑" }));
    const command = screen.getByLabelText("命令");
    fireEvent.change(command, { target: { value: "new-mcp" } });
    fireEvent.click(screen.getByRole("button", { name: "保存" }));
    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith("change_antigravity_mcp", {
        op: { op: "edit", name: "local-example", patch: { command: "new-mcp" } },
        revision: { pathKind: "global", sha256: "r1", exists: true },
      })
    );
  });

  it("MCP 编辑冲突保留当前草稿并提示重新核对，刷新修订号", async () => {
    let conflictOnce = true;
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "list_antigravity_projects") return [];
      if (cmd === "list_antigravity_resources") return base;
      if (cmd === "list_antigravity_mcp") return mcpDefault;
      if (cmd === "change_antigravity_mcp") {
        if (conflictOnce) {
          conflictOnce = false;
          throw "ANTIGRAVITY_MCP_STALE_REVISION: external";
        }
        return { pathKind: "global", sha256: "r2", exists: true };
      }
      return [];
    });
    render(<AntigravityResources />);
    expect(await screen.findByText("local-example")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "编辑" }));
    const command = screen.getByLabelText("命令");
    fireEvent.change(command, { target: { value: "draft-mcp" } });
    fireEvent.click(screen.getByRole("button", { name: "保存" }));
    expect(await screen.findByText(/当前草稿保留/)).toBeInTheDocument();
    expect(screen.getByLabelText("命令")).toHaveValue("draft-mcp");
  });

  it("冲突后重定基线：合并外部变更、保留草稿并标注脱敏字段不可比对", async () => {
    const initialMcp: AntigravityMcpFile = {
      servers: {
        "local-example": {
          transport: "stdio",
          configured: true,
          enabled: true,
          disabled: false,
          connected: null,
          connection: "unknown",
          command: "old",
          args: ["one"],
          cwd: null,
          serverUrl: null,
          url: null,
          env: { API_KEY: "__TU_ANTIGRAVITY_REDACTED__" },
          headers: {},
          hasOAuth: false,
        },
      },
      revision: { pathKind: "global", sha256: "r1", exists: true },
    };
    const latestMcp: AntigravityMcpFile = {
      servers: {
        "local-example": {
          ...initialMcp.servers["local-example"],
          command: "external",
          args: ["one", "two"],
          env: { API_KEY: "__TU_ANTIGRAVITY_REDACTED__", OTHER: "added" },
        },
      },
      revision: { pathKind: "global", sha256: "r2", exists: true },
    };
    let currentMcp = initialMcp;
    let failOnce = true;
    invokeMock.mockImplementation(async (cmd: string, args?: unknown) => {
      if (cmd === "list_antigravity_projects") return [];
      if (cmd === "list_antigravity_resources") return base;
      if (cmd === "list_antigravity_mcp") return currentMcp;
      if (cmd === "change_antigravity_mcp") {
        if (failOnce) {
          failOnce = false;
          currentMcp = latestMcp;
          throw "ANTIGRAVITY_MCP_STALE_REVISION: external";
        }
        return { pathKind: "global", sha256: "r3", exists: true };
      }
      void args;
      return [];
    });
    render(<AntigravityResources />);
    expect(await screen.findByText("local-example")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "编辑" }));
    fireEvent.change(screen.getByLabelText("命令"), { target: { value: "mine" } });
    fireEvent.change(screen.getByLabelText(/工作目录/), { target: { value: "newcwd" } });
    fireEvent.click(screen.getByRole("button", { name: "保存" }));
    expect(await screen.findByText(/脱敏字段无法比对隐藏内容/)).toBeInTheDocument();
    fireEvent.click(
      screen.getByRole("button", { name: "已核对重叠字段差异，确认以草稿覆盖并继续" })
    );
    expect(screen.getByLabelText(/启动参数/)).toHaveValue("one\ntwo");
    fireEvent.click(screen.getByRole("button", { name: "保存" }));
    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith("change_antigravity_mcp", {
        op: {
          op: "edit",
          name: "local-example",
          patch: { command: "mine", cwd: "newcwd" },
        },
        revision: { pathKind: "global", sha256: "r2", exists: true },
      })
    );
  });

  it('MCP 参数编辑用 "" 表达唯一空参数并提交解析后的数组', async () => {
    mockInvokes();
    render(<AntigravityResources />);
    expect(await screen.findByText("local-example")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "编辑" }));
    fireEvent.change(screen.getByLabelText(/启动参数/), {
      target: { value: `x\n""\n${JSON.stringify('""')}\n${JSON.stringify("b\nc")}` },
    });
    fireEvent.click(screen.getByRole("button", { name: "保存" }));
    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith("change_antigravity_mcp", {
        op: {
          op: "edit",
          name: "local-example",
          patch: { args: ["x", "", '""', "b\nc"] },
        },
        revision: { pathKind: "global", sha256: "r1", exists: true },
      })
    );
  });

  it("项目来源通过登记对象选择并传 projectId；消除首位标签重复", async () => {
    mockInvokes(base, mcpDefault, {
      projects: [{ id: "proj-1", path: "/tmp/proj", name: "proj-one", selectedAt: "now" }],
    });
    render(<AntigravityResources />);
    expect(await screen.findByText("pkg-a")).toBeInTheDocument();
    const select = screen.getByLabelText("项目来源");
    await waitFor(() => expect(screen.getByText("proj-one")).toBeInTheDocument());
    fireEvent.change(select, { target: { value: "proj-1" } });
    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith("list_antigravity_resources", {
        args: { projectId: "proj-1" },
      })
    );
    fireEvent.click(screen.getByRole("button", { name: "选择项目…" }));
    await waitFor(() => expect(invokeMock).toHaveBeenCalledWith("select_antigravity_project"));
  });

  it("MCP 启用/禁用操作后重新查询资源与 MCP 正式状态", async () => {
    mockInvokes();
    render(<AntigravityResources />);
    expect(await screen.findByText("local-example")).toBeInTheDocument();
    invokeMock.mockClear();
    // local-example disabled=true → 点击启用
    fireEvent.click(screen.getByRole("button", { name: "启用" }));
    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith("change_antigravity_mcp", {
        op: { op: "enable", name: "local-example" },
        revision: { pathKind: "global", sha256: "r1", exists: true },
      })
    );
    expect(invokeMock.mock.calls.some(([cmd]) => cmd === "list_antigravity_mcp")).toBe(true);
    expect(invokeMock.mock.calls.some(([cmd]) => cmd === "list_antigravity_resources")).toBe(true);
  });
  it("M4/M5 旧刷新检查晚到不得覆盖项目来源；检查恢复后回读最新 MCP 正式状态", async () => {
    let resolveCheck: ((v: string[]) => void) | null = null;
    let checkCount = 0;
    let recovered = false;
    invokeMock.mockImplementation(async (cmd: string, args?: unknown) => {
      if (cmd === "list_antigravity_projects")
        return [{ id: "proj-2", path: "/tmp/proj-two", name: "proj-two", selectedAt: "now" }];
      if (cmd === "list_antigravity_resources") {
        const projectId = (args as { args?: { projectId?: string } } | undefined)?.args?.projectId;
        if (projectId === "proj-2") {
          return {
            ...base,
            sources: [{ ...base.sources[0], id: "skill-b", name: "pkg-b" }],
          };
        }
        return base;
      }
      if (cmd === "list_antigravity_mcp") {
        if (!recovered) return mcpDefault;
        return {
          servers: {
            "recovered-mcp": {
              ...mcpDefault.servers["local-example"],
              command: "recovered",
            },
          },
          revision: { pathKind: "global", sha256: "r-recovered", exists: true },
        };
      }
      if (cmd === "check_antigravity_deployments") {
        checkCount += 1;
        if (checkCount === 1) return [];
        return await new Promise<string[]>((resolve) => {
          resolveCheck = resolve;
        });
      }
      return [];
    });
    render(<AntigravityResources />);
    expect(await screen.findByText("pkg-a")).toBeInTheDocument();
    expect(screen.getByText("local-example")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "刷新" }));
    await waitFor(() => expect(resolveCheck).not.toBeNull());
    fireEvent.change(screen.getByLabelText("项目来源"), { target: { value: "proj-2" } });
    expect(await screen.findByText("pkg-b")).toBeInTheDocument();
    // 部署检查模拟完成未完成恢复后再返回：检查前旧 MCP 不得作为最终状态保留
    recovered = true;
    resolveCheck!(["old notice"]);
    expect(await screen.findByText("recovered-mcp")).toBeInTheDocument();
    expect(screen.queryByText("local-example")).toBeNull();
    expect(screen.getByText("pkg-b")).toBeInTheDocument();
    expect(screen.queryByText("pkg-a")).toBeNull();
  });

  it("disables global MCP writes and shows hint when lockedByPreset is true", async () => {
    const lockedMcp = {
      ...mcpDefault,
      lockedByPreset: true,
    };
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "list_antigravity_resources") return base;
      if (cmd === "list_antigravity_mcp") return lockedMcp;
      if (cmd === "list_antigravity_projects") return [];
      if (cmd === "check_antigravity_deployments") return [];
      return [];
    });
    render(<AntigravityResources />);
    expect(
      await screen.findByText("当前生效的预设包含 MCP 配置，请先恢复默认预设后再编辑全局 MCP。")
    ).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "添加 MCP" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "编辑" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "启用" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "删除" })).toBeDisabled();
  });

  it("连续并发冲突返回 ANTIGRAVITY_MCP_MANUAL_RECOVERY 时展示双路径人工恢复提示且禁止直接 rebase 覆盖", async () => {
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "list_antigravity_resources") return base;
      if (cmd === "list_antigravity_mcp") return mcpDefault;
      if (cmd === "list_antigravity_projects") return [];
      if (cmd === "check_antigravity_deployments") return [];
      if (cmd === "change_antigravity_mcp") {
        throw "ANTIGRAVITY_MCP_MANUAL_RECOVERY: target=/Users/测试 用户/.gemini/antigravity/mcp_config.json | preserved=/Users/测试 用户/.gemini/antigravity/.mcp_tmp_123 | reason=consecutive_concurrent";
      }
      return [];
    });
    render(<AntigravityResources />);
    expect(await screen.findByText("local-example")).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "编辑" }));
    const cmdInput = screen.getByDisplayValue("example-mcp");
    fireEvent.change(cmdInput, { target: { value: "node" } });
    fireEvent.click(screen.getByRole("button", { name: "保存" }));

    expect(await screen.findByText("检测到连续并发修改，需人工核对 MCP 配置")).toBeInTheDocument();
    expect(
      screen.getByText("正式配置位置: /Users/测试 用户/.gemini/antigravity/mcp_config.json")
    ).toBeInTheDocument();
    expect(
      screen.getByText("留存版本位置: /Users/测试 用户/.gemini/antigravity/.mcp_tmp_123")
    ).toBeInTheDocument();
    // 禁止走普通 stale rebase 直接覆盖
    expect(screen.queryByRole("button", { name: "刷新并合并最新配置" })).toBeNull();
  });

  it("H08/I06: 人工恢复提示跨卸载持久化并阻塞 MCP 写入，确认已核对后重读并解除", async () => {
    let mcpReads = 0;
    let persistedRecoveries: Array<{
      recoveryKey: string;
      target: string;
      preserved: string;
      reason: string;
    }> = [];
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "list_antigravity_resources") return base;
      if (cmd === "list_antigravity_mcp") {
        mcpReads += 1;
        return { ...mcpDefault, manualRecoveries: persistedRecoveries };
      }
      if (cmd === "list_antigravity_mcp_manual_recoveries") return persistedRecoveries;
      if (cmd === "confirm_antigravity_mcp_manual_recovery") {
        mcpReads += 1;
        persistedRecoveries = [];
        return { ...mcpDefault, manualRecoveries: [] };
      }
      if (cmd === "list_antigravity_projects") return [];
      if (cmd === "check_antigravity_deployments") return [];
      if (cmd === "change_antigravity_mcp") {
        persistedRecoveries = [
          {
            recoveryKey: "/tmp/mcp_config.json|/tmp/.mcp_tmp_h08|consecutive_concurrent",
            target: "/tmp/mcp_config.json",
            preserved: "/tmp/.mcp_tmp_h08",
            reason: "consecutive_concurrent",
          },
        ];
        throw "ANTIGRAVITY_MCP_MANUAL_RECOVERY: target=/tmp/mcp_config.json | preserved=/tmp/.mcp_tmp_h08 | reason=consecutive_concurrent";
      }
      return [];
    });

    const { unmount } = render(<AntigravityResources />);
    expect(await screen.findByText("local-example")).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "启用" }));
    expect(await screen.findByTestId("antigravity-mcp-manual-recovery")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "添加 MCP" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "编辑" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "启用" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "删除" })).toBeDisabled();

    // 模拟完整重启/重建前端运行时：重新挂载后从后端读回持久化恢复记录并仍阻塞写入
    unmount();
    render(<AntigravityResources />);
    expect(await screen.findByTestId("antigravity-mcp-manual-recovery")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "添加 MCP" })).toBeDisabled();

    const readsBeforeConfirm = mcpReads;
    fireEvent.click(screen.getByRole("button", { name: "已核对并重读配置" }));

    await waitFor(() => {
      expect(mcpReads).toBeGreaterThan(readsBeforeConfirm);
      expect(screen.queryByTestId("antigravity-mcp-manual-recovery")).toBeNull();
    });
    expect(screen.getByRole("button", { name: "添加 MCP" })).toBeEnabled();
    expect(screen.getByRole("button", { name: "编辑" })).toBeEnabled();
  });

  it("I08: 结构化清理残余告警展示完整中文与空格路径且支持多条并存", async () => {
    const chinesePath = "/Users/测试 用户/.gemini/antigravity/work/隔离 残余 1";
    const secondPath = "/Users/测试 用户/.gemini/antigravity/work/隔离 残余 2";
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "list_antigravity_resources") return base;
      if (cmd === "list_antigravity_mcp") return mcpDefault;
      if (cmd === "list_antigravity_mcp_manual_recoveries") return [];
      if (cmd === "list_antigravity_projects") return [];
      if (cmd === "check_antigravity_deployments") return [];
      if (cmd === "change_antigravity_skill") {
        return {
          synced: ["skill-a"],
          issues: [
            {
              extensionId: "skill-a",
              code: "ANTIGRAVITY_PRESET_CLEANUP_RESIDUE",
              message: "leftover",
              state: "cleanup_residue",
            },
          ],
          cleanupWarnings: [
            {
              extensionId: "skill-a",
              operation: "deploy",
              residuePath: chinesePath,
              reason: "identity mismatch",
              businessCommitted: true,
            },
            {
              extensionId: "skill-b",
              operation: "migrate",
              residuePath: secondPath,
              reason: "delete failed",
              businessCommitted: true,
            },
          ],
        };
      }
      return [];
    });

    render(<AntigravityResources />);
    expect(await screen.findByText("pkg-a")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "同步" }));

    const banner = await screen.findByTestId("antigravity-cleanup-warnings");
    expect(banner).toBeInTheDocument();
    const paths = screen.getAllByTestId("cleanup-residue-path").map((el) => el.textContent);
    expect(paths).toEqual([chinesePath, secondPath]);
    expect(banner.textContent).toContain("操作已生效，但清理未完成");
  });

  it("agy_r6_j08_legacy_migration_failure_preserves_session_and_retries", async () => {
    const legacyKey = "tuvis:ag_mcp_manual_recovery";
    const legacyPayload = [
      {
        target: "/tmp/测试 目录;A/mcp_config.json",
        preserved: "/tmp/测试 目录;A/.mcp_tmp_1",
        reason: "first_swap_failed",
      },
    ];
    window.sessionStorage.setItem(legacyKey, JSON.stringify(legacyPayload));

    let migrationAttempts = 0;
    let persistedRecoveries: Array<{
      recoveryKey: string;
      target: string;
      preserved: string;
      reason: string;
      createdAt: string;
    }> = [];

    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "list_antigravity_resources") return base;
      if (cmd === "list_antigravity_mcp") {
        return { ...mcpDefault, manualRecoveries: persistedRecoveries };
      }
      if (cmd === "list_antigravity_mcp_manual_recoveries") {
        return persistedRecoveries;
      }
      if (cmd === "list_antigravity_projects") return [];
      if (cmd === "check_antigravity_deployments") return [];
      if (cmd === "migrate_legacy_antigravity_mcp_recoveries") {
        migrationAttempts += 1;
        if (migrationAttempts === 1) {
          throw "ANTIGRAVITY_DATABASE_READ_FAIL: simulated migration error";
        }
        persistedRecoveries = [
          {
            recoveryKey:
              "/tmp/测试 目录;A/mcp_config.json|/tmp/测试 目录;A/.mcp_tmp_1|first_swap_failed",
            target: "/tmp/测试 目录;A/mcp_config.json",
            preserved: "/tmp/测试 目录;A/.mcp_tmp_1",
            reason: "first_swap_failed",
            createdAt: "2026-12-18T00:00:00Z",
          },
        ];
        return persistedRecoveries;
      }
      return [];
    });

    render(<AntigravityResources />);
    expect(await screen.findByText("local-example")).toBeInTheDocument();

    // 1) 第一次迁移失败时：sessionStorage 中的旧记录不得被移除，面板仍保留记录与阻断状态
    await waitFor(() => {
      expect(migrationAttempts).toBe(1);
    });
    expect(window.sessionStorage.getItem(legacyKey)).not.toBeNull();
    expect(await screen.findByTestId("antigravity-mcp-manual-recovery")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "添加 MCP" })).toBeDisabled();

    // 2) 传入空列表不得清掉待迁移项
    setAntigravityMcpRecoveriesFromBackend([], false);
    expect(window.sessionStorage.getItem(legacyKey)).not.toBeNull();
    expect(getAntigravityMcpRecoveries().length).toBeGreaterThan(0);

    // 3) 第二次重试迁移成功后，才移除 sessionStorage 旧数据并刷新后端恢复列表
    const refreshed = await refreshAntigravityMcpRecoveries();
    expect(migrationAttempts).toBe(2);
    expect(window.sessionStorage.getItem(legacyKey)).toBeNull();
    expect(refreshed).toHaveLength(1);
    expect(refreshed[0].recoveryKey).toBeTruthy();
    expect(refreshed[0].createdAt).toBeTruthy();
    expect(await screen.findByTestId("antigravity-mcp-manual-recovery")).toBeInTheDocument();
  });

  it("agy_r6_j10_cleanup_warnings_copy_and_dedup_with_special_path", async () => {
    const specialPath = "/tmp/测试 目录;A/skill-x";
    const originalClipboard = Object.getOwnPropertyDescriptor(window.navigator, "clipboard");
    const writeText = vi.fn(async () => {});
    Object.defineProperty(window.navigator, "clipboard", {
      configurable: true,
      value: { writeText },
    });

    try {
      invokeMock.mockImplementation(async (cmd: string) => {
        if (cmd === "list_antigravity_resources") return base;
        if (cmd === "list_antigravity_mcp") return mcpDefault;
        if (cmd === "list_antigravity_mcp_manual_recoveries") return [];
        if (cmd === "list_antigravity_projects") return [];
        if (cmd === "check_antigravity_deployments") return [];
        if (cmd === "change_antigravity_skill") {
          return {
            synced: ["skill-a"],
            issues: [
              {
                extensionId: "skill-x",
                code: "ANTIGRAVITY_PRESET_CLEANUP_RESIDUE",
                message: "leftover",
                state: "cleanup_residue",
              },
            ],
            cleanupWarnings: [
              {
                extensionId: "skill-x",
                operation: "deploy",
                residuePath: specialPath,
                reason: "identity mismatch; preserved",
                businessCommitted: true,
              },
            ],
          };
        }
        return [];
      });

      render(<AntigravityResources />);
      expect(await screen.findByText("pkg-a")).toBeInTheDocument();

      // 首次触发同步：渲染结构化告警且支持逐字复制特殊路径
      fireEvent.click(screen.getByRole("button", { name: "同步" }));
      const banner = await screen.findByTestId("antigravity-cleanup-warnings");
      expect(banner.textContent).toContain("skill-x");
      expect(banner.textContent).toContain("deploy");
      expect(banner.textContent).toContain("操作已生效，但清理未完成");
      expect(banner.textContent).toContain("identity mismatch; preserved");
      expect(screen.getAllByTestId("cleanup-residue-path").map((el) => el.textContent)).toEqual([
        specialPath,
      ]);

      fireEvent.click(screen.getByRole("button", { name: "复制路径" }));
      await waitFor(() => {
        expect(writeText).toHaveBeenCalledWith(specialPath);
      });

      // 重复刷新/再次同步返回相同告警时，不得重复渲染同一条告警
      fireEvent.click(screen.getByRole("button", { name: "同步" }));
      await waitFor(() => {
        expect(
          invokeMock.mock.calls.filter(([cmd]) => cmd === "change_antigravity_skill")
        ).toHaveLength(2);
      });
      expect(screen.getAllByTestId("cleanup-residue-path").map((el) => el.textContent)).toEqual([
        specialPath,
      ]);
    } finally {
      if (originalClipboard) {
        Object.defineProperty(window.navigator, "clipboard", originalClipboard);
      } else {
        Reflect.deleteProperty(window.navigator, "clipboard");
      }
    }
  });

  it("插件来源保持只读，已在仓库的发现来源标明已在仓库而不显示导入按钮", async () => {
    mockInvokes({
      sources: [
        {
          id: "repo-alpha",
          kind: "skill",
          name: "alpha",
          origin: "repo",
          scope: null,
          managed: false,
          conflict: false,
          revision: "r1",
          origins: [{ id: "repo-alpha", label: "repo", path: "/home/.tuvis/skills/alpha" }],
        },
        {
          id: "shared-alpha",
          kind: "skill",
          name: "alpha",
          origin: "agents-shared",
          scope: null,
          managed: false,
          conflict: false,
          revision: "r2",
          origins: [
            { id: "shared-alpha", label: "agents-shared", path: "/home/.agents/skills/alpha" },
          ],
        },
        {
          id: "plugin-skill",
          kind: "skill",
          name: "troubleshooting",
          origin: "plugin:global:chrome-devtools-plugin:skill",
          scope: null,
          managed: false,
          conflict: false,
          revision: "r3",
          origins: [
            {
              id: "plugin-skill",
              label: "plugin:global:chrome-devtools-plugin:skill",
              path: "/home/.gemini/config/plugins/chrome-devtools-plugin/skills/troubleshooting",
            },
          ],
        },
        {
          id: "new-skill",
          kind: "skill",
          name: "fresh-skill",
          origin: "agents-shared",
          scope: null,
          managed: false,
          conflict: false,
          revision: "r4",
          origins: [
            { id: "new-skill", label: "agents-shared", path: "/home/.agents/skills/fresh-skill" },
          ],
        },
      ],
      appInstalled: true,
      cliInstalled: true,
      skillWrite: true,
      mcpWrite: true,
    });

    render(<AntigravityResources />);
    await screen.findByText("fresh-skill");
    // 只有未入库且非插件的 fresh-skill 才显示导入按钮
    expect(screen.getAllByRole("button", { name: "导入" })).toHaveLength(1);
    expect(screen.getByText("✓ 全局仓库")).toBeInTheDocument();
    expect(screen.getByText("只读")).toBeInTheDocument();
    expect(screen.getByText("/home/.agents/skills/fresh-skill")).toBeInTheDocument();
  });

  it("compact-card 模式：不展开 50 行 repo Skill 列表，提供全局 MCP 与项目外部来源弹窗入口", async () => {
    mockInvokes({
      sources: [
        {
          id: "skill-alpha",
          kind: "skill",
          name: "alpha",
          origin: "repo",
          scope: "shared",
          managed: true,
          conflict: false,
          revision: "r1",
          origins: [{ id: "skill-alpha", label: "repo", path: "/home/.tuvis/skills/alpha" }],
        },
        {
          id: "ext-fresh",
          kind: "skill",
          name: "fresh-ext",
          origin: "agents-shared",
          scope: null,
          managed: false,
          conflict: false,
          revision: "r2",
          origins: [
            { id: "ext-fresh", label: "agents-shared", path: "/home/.agents/skills/fresh-ext" },
          ],
        },
      ],
      appInstalled: true,
      cliInstalled: true,
      skillWrite: true,
      mcpWrite: true,
    });

    render(<AntigravityResources mode="compact-card" />);
    const card = await screen.findByTestId("antigravity-compact-card");
    expect(card).toBeInTheDocument();
    // 紧凑卡片不直接铺开 repo Skill 列表
    expect(screen.queryByTestId("antigravity-resources")).not.toBeInTheDocument();
    expect(screen.queryByText("alpha")).not.toBeInTheDocument();
    expect(screen.getByText("受管副本：1")).toBeInTheDocument();

    fireEvent.click(screen.getByTestId("ag-compact-mcp-btn"));
    expect(await screen.findByTestId("antigravity-mcp-panel")).toBeInTheDocument();

    fireEvent.click(screen.getByTestId("ag-compact-external-btn"));
    const externalPanel = await screen.findByTestId("antigravity-external-panel");
    expect(within(externalPanel).getByText("fresh-ext")).toBeInTheDocument();
  });
});
