// tests/antigravityPresetIntegration.test.tsx — G07: 同页预设应用/恢复后 MCP 编辑锁实时刷新
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/i18n";
import { PresetList } from "@/components/presets/PresetList";
import { AntigravityResources } from "@/components/resources/AntigravityResources";
import { resetAntigravityMcpRecoveriesForTest } from "@/lib/antigravityRecovery";
import type { EnabledTool } from "@/lib/query/queries/tools";

const { invokeMock, toastMock } = vi.hoisted(() => ({
  invokeMock: vi.fn(),
  toastMock: { success: vi.fn(), error: vi.fn(), warning: vi.fn(), info: vi.fn() },
}));
vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeMock }));
vi.mock("sonner", () => ({ toast: toastMock }));

beforeAll(async () => {
  await i18n.changeLanguage("zh");
});

const TOOL_AG: EnabledTool & {
  antigravitySkillWrite: boolean;
  antigravityMcpSupported: boolean;
} = {
  id: "antigravity",
  label: "Antigravity",
  skillToggleSupported: true,
  mcpSupported: true,
  pluginSupported: false,
  antigravitySkillWrite: true,
  antigravityMcpSupported: true,
};

const MCP_PRESET = {
  id: "p-ag-mcp",
  name: "AG MCP 预设",
  description: "含 MCP",
  scope: "tool",
  boundTool: "antigravity",
  items: [{ extensionId: "mcp-a", kind: "mcp", extensionName: "mcp-a" }],
};

const SKILL_PRESET = {
  id: "p-ag-skill",
  name: "AG 纯 Skill 预设",
  description: "纯 Skill",
  scope: "tool",
  boundTool: "antigravity",
  items: [{ extensionId: "skill-a", kind: "skill", extensionName: "pkg-a" }],
};

describe("AntigravityResources + PresetList 同页 MCP 编辑锁刷新 (G07)", () => {
  let lockedByPreset = false;
  let activePresets: Array<{ toolId: string; presetId: string }> = [];
  let listMcpCalls = 0;

  beforeEach(() => {
    lockedByPreset = false;
    activePresets = [];
    listMcpCalls = 0;
    resetAntigravityMcpRecoveriesForTest();
    invokeMock.mockReset();
    toastMock.success.mockReset();
    toastMock.error.mockReset();
    toastMock.warning.mockReset();

    invokeMock.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === "list_enabled_tools") return [TOOL_AG];
      if (cmd === "list_presets") return [MCP_PRESET, SKILL_PRESET];
      if (cmd === "list_active_presets") return [...activePresets];
      if (cmd === "list_antigravity_resources") {
        return {
          appInstalled: true,
          cliInstalled: true,
          skillWrite: true,
          mcpWrite: true,
          sources: [],
        };
      }
      if (cmd === "list_antigravity_projects") return [];
      if (cmd === "check_antigravity_deployments") return [];
      if (cmd === "list_antigravity_mcp") {
        listMcpCalls += 1;
        return {
          servers: {
            "srv-1": { command: "npx", args: [], disabled: false, valid: true, configured: true },
          },
          revision: { pathKind: "global", sha256: "s1", exists: true },
          lockedByPreset,
        };
      }
      if (cmd === "preview_apply_preset") {
        return {
          toEnable: ["mcp-a"],
          filtered: [],
          toDisable: [],
          toStash: [],
          residentExempt: [],
          previewRevision: "prev-1",
        };
      }
      if (cmd === "apply_preset") {
        const pid = args?.presetId as string;
        activePresets = [{ toolId: "antigravity", presetId: pid }];
        if (pid === MCP_PRESET.id) {
          lockedByPreset = true;
        }
        return {
          successCount: 1,
          skipped: [],
          disabled: [],
          stashed: [],
          failures: [],
          conflicts: [],
        };
      }
      if (cmd === "preview_antigravity_restore") {
        return {
          hasBase: true,
          conflicts: [],
          skills: [],
          mcpAction: "restore",
          previewRevision: "rest-1",
        };
      }
      if (cmd === "restore_preset") {
        activePresets = [];
        lockedByPreset = false;
        return {
          restoredMam: [],
          restoredNative: [],
          conflicts: [],
        };
      }
      return [];
    });
  });

  function renderPage() {
    const qc = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    });
    return render(
      <QueryClientProvider client={qc}>
        <AntigravityResources />
        <PresetList extensions={[]} />
      </QueryClientProvider>
    );
  }

  it("未锁 → 应用含 MCP 预设 → 锁定编辑 → 恢复默认 → 解除锁定（预览/取消不触发额外刷新）", async () => {
    renderPage();

    // 初始未锁定：添加/编辑/停用/删除按钮均可用
    expect(await screen.findByText("srv-1")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "添加 MCP" })).toBeEnabled();
    expect(screen.getByRole("button", { name: "编辑" })).toBeEnabled();
    expect(screen.getByRole("button", { name: "撤销分配" })).toBeEnabled();
    expect(screen.getByRole("button", { name: "删除" })).toBeEnabled();

    expect(await screen.findByText("AG MCP 预设")).toBeInTheDocument();
    const callsBeforePreview = listMcpCalls;
    // 打开 AG MCP 预设开关（仅预览），再取消：不触发写请求也不刷新 list_antigravity_mcp
    const switches = screen.getAllByRole("switch");
    fireEvent.click(switches[0]);
    expect(await screen.findByRole("button", { name: /确认应用/ })).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "取消" }));
    expect(listMcpCalls).toBe(callsBeforePreview);

    // 正式应用含 MCP 预设
    fireEvent.click(screen.getAllByRole("switch")[0]);
    fireEvent.click(await screen.findByRole("button", { name: /确认应用/ }));

    // 同页资源面板自动刷新并锁定所有 MCP 写入按钮
    expect(
      await screen.findByText("当前生效的预设包含 MCP 配置，请先恢复默认预设后再编辑全局 MCP。")
    ).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "添加 MCP" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "编辑" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "撤销分配" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "删除" })).toBeDisabled();
    await waitFor(() => {
      expect(screen.queryByRole("button", { name: /确认应用/ })).toBeNull();
    });

    // 恢复默认预设
    fireEvent.click(screen.getAllByRole("switch")[0]);
    fireEvent.click(await screen.findByRole("button", { name: "确定" }));

    await waitFor(() => {
      expect(
        screen.queryByText("当前生效的预设包含 MCP 配置，请先恢复默认预设后再编辑全局 MCP。")
      ).toBeNull();
    });
    expect(screen.getByRole("button", { name: "添加 MCP" })).toBeEnabled();
    expect(screen.getByRole("button", { name: "编辑" })).toBeEnabled();
    expect(screen.getByRole("button", { name: "撤销分配" })).toBeEnabled();
    expect(screen.getByRole("button", { name: "删除" })).toBeEnabled();
  });

  it("应用纯 Skill 预设且无 MCP 基底时保持 MCP 可编辑", async () => {
    renderPage();
    expect(await screen.findByText("srv-1")).toBeInTheDocument();
    expect(await screen.findByText("AG 纯 Skill 预设")).toBeInTheDocument();
    const switches = screen.getAllByRole("switch");
    fireEvent.click(switches[1]);
    fireEvent.click(await screen.findByRole("button", { name: /确认应用/ }));
    await waitFor(() => {
      expect(toastMock.success).toHaveBeenCalled();
    });
    expect(screen.getByRole("button", { name: "添加 MCP" })).toBeEnabled();
    expect(screen.getByRole("button", { name: "编辑" })).toBeEnabled();
  });

  it("H07/H08/I07: 预设应用触发 ANTIGRAVITY_MCP_MANUAL_RECOVERY 时预设区与资源区联动展示并阻断后续切换/写入", async () => {
    let persistedRecoveries: Array<{
      recoveryKey: string;
      target: string;
      preserved: string;
      reason: string;
    }> = [];
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "list_enabled_tools") return [TOOL_AG];
      if (cmd === "list_presets") return [MCP_PRESET, SKILL_PRESET];
      if (cmd === "list_active_presets") return activePresets;
      if (cmd === "list_antigravity_resources") {
        return {
          appInstalled: true,
          cliInstalled: false,
          skillWrite: true,
          mcpWrite: true,
          sources: [],
        };
      }
      if (cmd === "list_antigravity_mcp") {
        listMcpCalls += 1;
        return {
          path: "/tmp/mcp_config.json",
          revision: { pathKind: "global", sha256: "rev-1", exists: true },
          lockedByPreset,
          manualRecoveries: persistedRecoveries,
          servers: { "srv-1": { command: "npx", args: [], disabled: false } },
        };
      }
      if (cmd === "list_antigravity_mcp_manual_recoveries") return persistedRecoveries;
      if (cmd === "confirm_antigravity_mcp_manual_recovery") {
        listMcpCalls += 1;
        persistedRecoveries = [];
        return {
          path: "/tmp/mcp_config.json",
          revision: { pathKind: "global", sha256: "rev-2", exists: true },
          lockedByPreset,
          manualRecoveries: [],
          servers: { "srv-1": { command: "npx", args: [], disabled: false } },
        };
      }
      if (cmd === "list_antigravity_projects") return [];
      if (cmd === "check_antigravity_deployments") return [];
      if (cmd === "preview_apply_preset") {
        return {
          toEnable: ["mcp-a"],
          toDisable: [],
          toStash: [],
          filtered: [],
          residentExempt: [],
          conflicts: [],
          antigravityScopeChanges: [],
          previewRevision: "prev-1",
          touchesMcp: true,
          mcpManualRecoveryBlocked: persistedRecoveries.length > 0,
        };
      }
      if (cmd === "apply_preset") {
        persistedRecoveries = [
          {
            recoveryKey: "/tmp/mcp_config.json|/tmp/.mcp_tmp_h07|consecutive_concurrent",
            target: "/tmp/mcp_config.json",
            preserved: "/tmp/.mcp_tmp_h07",
            reason: "consecutive_concurrent",
          },
        ];
        return {
          successCount: 0,
          failures: [
            "mcp-a: ANTIGRAVITY_MCP_MANUAL_RECOVERY: target=/tmp/mcp_config.json | preserved=/tmp/.mcp_tmp_h07 | reason=consecutive_concurrent",
          ],
          conflicts: [],
          stashed: [],
          disabled: [],
          removed: [],
          restoredNative: [],
        };
      }
      return [];
    });

    renderPage();
    expect(await screen.findByText("srv-1")).toBeInTheDocument();
    expect(await screen.findByText("AG MCP 预设")).toBeInTheDocument();

    fireEvent.click(screen.getAllByRole("switch")[0]);
    fireEvent.click(await screen.findByRole("button", { name: /确认应用/ }));
    await waitFor(() => {
      expect(toastMock.error).toHaveBeenCalled();
    });
    // 关闭失败后保留的确认弹窗，验证同页预设区与资源区联动展示与阻断
    fireEvent.click(screen.getByRole("button", { name: "取消" }));

    // 预设区与资源区同时展示持久化人工恢复横幅（共 2 处）
    await waitFor(() => {
      expect(screen.getAllByTestId("antigravity-mcp-manual-recovery")).toHaveLength(2);
    });
    // MCP 预设开关与资源页 MCP 写按钮均被阻断；无 MCP 基底时纯 Skill 预设开关保持可用
    expect(screen.getAllByRole("switch")[0]).toBeDisabled();
    expect(screen.getAllByRole("switch")[1]).toBeEnabled();
    expect(screen.getByRole("button", { name: "添加 MCP" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "编辑" })).toBeDisabled();

    const beforeConfirmReads = listMcpCalls;
    fireEvent.click(screen.getAllByRole("button", { name: "已核对并重读配置" })[0]);
    await waitFor(() => {
      expect(listMcpCalls).toBeGreaterThan(beforeConfirmReads);
      expect(screen.queryAllByTestId("antigravity-mcp-manual-recovery")).toHaveLength(0);
    });
    expect(screen.getAllByRole("switch")[0]).toBeEnabled();
    expect(screen.getByRole("button", { name: "添加 MCP" })).toBeEnabled();
  });

  it("I07: 存在 MCP 基底(lockedByPreset=true)且人工恢复锁激活时，纯 Skill 预设也被阻断", async () => {
    lockedByPreset = true;
    const recoveries = [
      {
        recoveryKey: "/tmp/mcp_config.json|/tmp/.mcp_tmp_i07|consecutive_concurrent",
        target: "/tmp/mcp_config.json",
        preserved: "/tmp/.mcp_tmp_i07",
        reason: "consecutive_concurrent",
      },
    ];
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "list_enabled_tools") return [TOOL_AG];
      if (cmd === "list_presets") return [MCP_PRESET, SKILL_PRESET];
      if (cmd === "list_active_presets") return activePresets;
      if (cmd === "list_antigravity_resources") {
        return {
          appInstalled: true,
          cliInstalled: false,
          skillWrite: true,
          mcpWrite: true,
          sources: [],
        };
      }
      if (cmd === "list_antigravity_mcp") {
        return {
          path: "/tmp/mcp_config.json",
          revision: { pathKind: "global", sha256: "rev-1", exists: true },
          lockedByPreset: true,
          manualRecoveries: recoveries,
          servers: { "srv-1": { command: "npx", args: [], disabled: false } },
        };
      }
      if (cmd === "list_antigravity_mcp_manual_recoveries") return recoveries;
      if (cmd === "list_antigravity_projects") return [];
      if (cmd === "check_antigravity_deployments") return [];
      return [];
    });

    renderPage();
    expect(await screen.findByText("AG 纯 Skill 预设")).toBeInTheDocument();
    await waitFor(() => {
      expect(screen.getAllByTestId("antigravity-mcp-manual-recovery")).toHaveLength(2);
      expect(screen.getAllByRole("switch")[1]).toBeDisabled();
    });
  });

  it("agy_r6_j09_dual_panels_share_confirm_revision_and_stale_draft_behavior", async () => {
    const rec1 = {
      recoveryKey: "/tmp/mcp_config.json|/tmp/.mcp_tmp_j09|consecutive_concurrent",
      target: "/tmp/mcp_config.json",
      preserved: "/tmp/.mcp_tmp_j09",
      reason: "consecutive_concurrent",
    };
    let persistedRecoveries: Array<typeof rec1> = [];
    let currentServerRev = "rev-1";
    let nextConfirmMode: "conflict" | "reread_fail" | "ok" = "conflict";
    let holdSlowOldListMcp = false;
    let resolveSlowOldListMcp: (() => void) | null = null;
    const confirmCalls: Array<Record<string, unknown> | undefined> = [];

    invokeMock.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === "list_enabled_tools") return [TOOL_AG];
      if (cmd === "list_presets") return [MCP_PRESET, SKILL_PRESET];
      if (cmd === "list_active_presets") return activePresets;
      if (cmd === "list_antigravity_resources") {
        return {
          appInstalled: true,
          cliInstalled: false,
          skillWrite: true,
          mcpWrite: true,
          sources: [],
        };
      }
      if (cmd === "list_antigravity_projects") return [];
      if (cmd === "check_antigravity_deployments") return [];
      if (cmd === "list_antigravity_mcp") {
        listMcpCalls += 1;
        if (holdSlowOldListMcp) {
          holdSlowOldListMcp = false;
          const staleRev = currentServerRev;
          const staleRecoveries = [...persistedRecoveries];
          await new Promise<void>((resolve) => {
            resolveSlowOldListMcp = resolve;
          });
          return {
            path: "/tmp/mcp_config.json",
            revision: { pathKind: "global", sha256: staleRev, exists: true },
            lockedByPreset,
            manualRecoveries: staleRecoveries,
            servers: {
              "srv-1": { command: "npx", args: [], disabled: false, valid: true, configured: true },
            },
          };
        }
        return {
          path: "/tmp/mcp_config.json",
          revision: { pathKind: "global", sha256: currentServerRev, exists: true },
          lockedByPreset,
          manualRecoveries: persistedRecoveries,
          servers: {
            "srv-1": { command: "npx", args: [], disabled: false, valid: true, configured: true },
          },
        };
      }
      if (cmd === "list_antigravity_mcp_manual_recoveries") return persistedRecoveries;
      if (cmd === "confirm_antigravity_mcp_manual_recovery") {
        confirmCalls.push(args);
        if (nextConfirmMode === "conflict") {
          throw "ANTIGRAVITY_MCP_REVISION_CONFLICT: 正式 MCP 配置版本已变化，请重新核对并重读配置";
        }
        if (nextConfirmMode === "reread_fail") {
          throw "ANTIGRAVITY_MCP_PARSE_JSON: parse failed";
        }
        persistedRecoveries = [];
        return {
          path: "/tmp/mcp_config.json",
          revision: { pathKind: "global", sha256: currentServerRev, exists: true },
          lockedByPreset,
          manualRecoveries: [],
          servers: {
            "srv-1": { command: "npx", args: [], disabled: false, valid: true, configured: true },
          },
        };
      }
      if (cmd === "preview_apply_preset") {
        return {
          toEnable: ["mcp-a"],
          toDisable: [],
          toStash: [],
          filtered: [],
          residentExempt: [],
          conflicts: [],
          antigravityScopeChanges: [],
          previewRevision: "prev-1",
          touchesMcp: true,
          mcpManualRecoveryBlocked: persistedRecoveries.length > 0,
        };
      }
      if (cmd === "apply_preset") {
        persistedRecoveries = [rec1];
        return {
          successCount: 0,
          failures: [
            `mcp-a: ANTIGRAVITY_MCP_MANUAL_RECOVERY: target=${rec1.target} | preserved=${rec1.preserved} | reason=${rec1.reason}`,
          ],
          conflicts: [],
          stashed: [],
          disabled: [],
          removed: [],
          restoredNative: [],
        };
      }
      return [];
    });

    renderPage();
    expect(await screen.findByText("srv-1")).toBeInTheDocument();
    expect(await screen.findByText("AG MCP 预设")).toBeInTheDocument();

    // 1. 资源页打开 MCP 编辑并留下未保存草稿
    fireEvent.click(screen.getByRole("button", { name: "编辑" }));
    const cmdInput = screen.getByLabelText("命令") as HTMLInputElement;
    fireEvent.change(cmdInput, { target: { value: "node" } });
    expect(cmdInput.value).toBe("node");

    // 2. 应用含 MCP 预设触发人工恢复锁
    fireEvent.click(screen.getAllByRole("switch")[0]);
    fireEvent.click(await screen.findByRole("button", { name: /确认应用/ }));
    await waitFor(() => {
      expect(toastMock.error).toHaveBeenCalled();
    });
    fireEvent.click(screen.getByRole("button", { name: "取消" }));
    await waitFor(() => {
      expect(screen.getAllByTestId("antigravity-mcp-manual-recovery")).toHaveLength(2);
    });

    // 3. 预设页点击「已核对并重读配置」：必须传入用户核对时看到的 expectedRevision ("rev-1") 与完整恢复记录键集合；
    //    后端返回版本冲突时，保留锁定、不清除恢复记录并提示重新核对
    toastMock.error.mockClear();
    const presetConfirmBtn = screen.getAllByRole("button", { name: "已核对并重读配置" })[1];
    fireEvent.click(presetConfirmBtn);
    await waitFor(() => {
      expect(confirmCalls).toHaveLength(1);
      expect(toastMock.error).toHaveBeenCalled();
    });
    expect(confirmCalls[0]).toEqual({
      expectedRevision: "rev-1",
      expectedKeys: [rec1.recoveryKey],
    });
    expect(screen.getAllByTestId("antigravity-mcp-manual-recovery")).toHaveLength(2);
    expect(screen.getAllByRole("switch")[0]).toBeDisabled();

    // 4. 重读失败时继续保持锁定
    nextConfirmMode = "reread_fail";
    toastMock.error.mockClear();
    fireEvent.click(screen.getAllByRole("button", { name: "已核对并重读配置" })[1]);
    await waitFor(() => {
      expect(confirmCalls).toHaveLength(2);
      expect(toastMock.error).toHaveBeenCalled();
    });
    expect(screen.getAllByTestId("antigravity-mcp-manual-recovery")).toHaveLength(2);
    expect(screen.getAllByRole("switch")[0]).toBeDisabled();

    // 5. 制造一个在确认前发出的慢响应 list_antigravity_mcp（携带旧 rev-1 与旧恢复记录），
    //    并更新正式版本为 rev-2 后从预设页确认恢复成功
    holdSlowOldListMcp = true;
    window.dispatchEvent(new Event("tuvis:antigravity-changed"));
    currentServerRev = "rev-2";
    nextConfirmMode = "ok";
    fireEvent.click(screen.getAllByRole("button", { name: "已核对并重读配置" })[1]);

    await waitFor(() => {
      expect(screen.queryAllByTestId("antigravity-mcp-manual-recovery")).toHaveLength(0);
    });

    // 资源页保留旧草稿但标记为过期/需重新核对，禁止用旧 revision 直接保存
    expect((screen.getByLabelText("命令") as HTMLInputElement).value).toBe("node");
    expect(screen.getByRole("button", { name: "保存" })).toBeDisabled();

    // 6. 晚到的旧 list_antigravity_mcp 响应不得覆盖已确认后的最新状态
    resolveSlowOldListMcp?.();
    await waitFor(() => {
      expect(screen.queryAllByTestId("antigravity-mcp-manual-recovery")).toHaveLength(0);
    });
    expect(screen.getAllByRole("switch")[0]).toBeEnabled();
  });

  it("agy_r6_j10_preset_apply_and_restore_surface_cleanup_warning_details", async () => {
    const applyResiduePath = "/tmp/测试 目录;A/backup/skill-a";
    const restoreResiduePath = "/tmp/测试 目录;A/backup/skill-b";
    const originalClipboard = Object.getOwnPropertyDescriptor(window.navigator, "clipboard");
    const writeText = vi.fn(async () => {});
    Object.defineProperty(window.navigator, "clipboard", {
      configurable: true,
      value: { writeText },
    });

    try {
      invokeMock.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
        if (cmd === "list_enabled_tools") return [TOOL_AG];
        if (cmd === "list_presets") return [SKILL_PRESET];
        if (cmd === "list_active_presets") return [...activePresets];
        if (cmd === "list_antigravity_resources") {
          return {
            appInstalled: true,
            cliInstalled: true,
            skillWrite: true,
            mcpWrite: true,
            sources: [],
          };
        }
        if (cmd === "list_antigravity_projects") return [];
        if (cmd === "check_antigravity_deployments") return [];
        if (cmd === "list_antigravity_mcp") {
          return {
            servers: {},
            revision: { pathKind: "global", sha256: "s1", exists: true },
            lockedByPreset: false,
            manualRecoveries: [],
          };
        }
        if (cmd === "list_antigravity_mcp_manual_recoveries") return [];
        if (cmd === "preview_apply_preset") {
          return {
            toEnable: ["skill-a"],
            filtered: [],
            toDisable: ["skill-old"],
            toStash: [],
            residentExempt: [],
            previewRevision: "prev-j10",
          };
        }
        if (cmd === "apply_preset") {
          const pid = args?.presetId as string;
          activePresets = [{ toolId: "antigravity", presetId: pid }];
          return {
            successCount: 1,
            skipped: [],
            disabled: ["skill-old"],
            stashed: [],
            removed: [],
            restoredNative: [],
            failures: [],
            conflicts: [],
            cleanupWarnings: ["ANTIGRAVITY_PRESET_CLEANUP_RESIDUE: skill-old"],
            cleanupWarningDetails: [
              {
                extensionId: "skill-old",
                operation: "disable",
                residuePath: applyResiduePath,
                reason: "identity mismatch; preserved",
                businessCommitted: true,
              },
            ],
          };
        }
        if (cmd === "preview_antigravity_restore") {
          return {
            hasBase: true,
            conflicts: [],
            items: [],
            previewRevision: "rest-j10",
          };
        }
        if (cmd === "restore_preset") {
          activePresets = [];
          return {
            restoredMam: [],
            restoredNative: [],
            conflicts: [],
            cleanupWarnings: ["ANTIGRAVITY_PRESET_CLEANUP_RESIDUE: skill-a"],
            cleanupWarningDetails: [
              {
                extensionId: "skill-a",
                operation: "disable",
                residuePath: restoreResiduePath,
                reason: "quarantine remove failed",
                businessCommitted: true,
              },
            ],
          };
        }
        return [];
      });

      renderPage();
      expect(await screen.findByText("AG 纯 Skill 预设")).toBeInTheDocument();

      // 1) 应用预设（含切换停用）：PresetList 直接展示 AntigravityCleanupWarningsBanner 且可逐字复制
      fireEvent.click(screen.getAllByRole("switch")[0]);
      fireEvent.click(await screen.findByRole("button", { name: /确认应用/ }));

      const bannerAfterApply = await screen.findByTestId("antigravity-cleanup-warnings");
      expect(bannerAfterApply.textContent).toContain("skill-old");
      expect(bannerAfterApply.textContent).toContain("操作已生效，但清理未完成");
      expect(screen.getAllByTestId("cleanup-residue-path").map((el) => el.textContent)).toContain(
        applyResiduePath
      );

      fireEvent.click(screen.getAllByRole("button", { name: "复制路径" })[0]);
      await waitFor(() => {
        expect(writeText).toHaveBeenCalledWith(applyResiduePath);
      });

      // 2) 恢复默认：PresetList 展示 restore 返回的 cleanupWarningDetails 且可逐字复制
      fireEvent.click(screen.getAllByRole("switch")[0]);
      fireEvent.click(await screen.findByRole("button", { name: "确定" }));

      await waitFor(() => {
        expect(screen.getAllByTestId("cleanup-residue-path").map((el) => el.textContent)).toContain(
          restoreResiduePath
        );
      });
      const copyButtons = screen.getAllByRole("button", { name: "复制路径" });
      fireEvent.click(copyButtons[copyButtons.length - 1]);
      await waitFor(() => {
        expect(writeText).toHaveBeenCalledWith(restoreResiduePath);
      });
    } finally {
      if (originalClipboard) {
        Object.defineProperty(window.navigator, "clipboard", originalClipboard);
      } else {
        Reflect.deleteProperty(window.navigator, "clipboard");
      }
    }
  });

  it("agy_r7_k08_confirm_uses_reviewed_snapshot_keys_not_live_global_store", async () => {
    const recA = {
      recoveryKey: "/tmp/mcp_config.json|/tmp/.mcp_tmp_a|conflict_a",
      target: "/tmp/mcp_config.json",
      preserved: "/tmp/.mcp_tmp_a",
      reason: "conflict_a",
      revisionTag: "tag-a",
      createdAt: "2026-12-18T00:00:00Z",
    };
    const recB = {
      recoveryKey: "/tmp/mcp_config.json|/tmp/.mcp_tmp_b|conflict_b",
      target: "/tmp/mcp_config.json",
      preserved: "/tmp/.mcp_tmp_b",
      reason: "conflict_b",
      revisionTag: "tag-b",
      createdAt: "2026-12-18T00:01:00Z",
    };
    let backendRecoveries = [recA];
    const confirmCalls: Array<Record<string, unknown> | undefined> = [];

    invokeMock.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === "list_enabled_tools") return [TOOL_AG];
      if (cmd === "list_presets") return [MCP_PRESET];
      if (cmd === "list_active_presets") return [];
      if (cmd === "list_antigravity_resources") {
        return {
          appInstalled: true,
          cliInstalled: false,
          skillWrite: true,
          mcpWrite: true,
          sources: [],
        };
      }
      if (cmd === "list_antigravity_projects") return [];
      if (cmd === "check_antigravity_deployments") return [];
      if (cmd === "list_antigravity_mcp") {
        return {
          path: "/tmp/mcp_config.json",
          revision: { pathKind: "global", sha256: "rev-a", exists: true },
          lockedByPreset: false,
          manualRecoveries: backendRecoveries,
          servers: {},
        };
      }
      if (cmd === "list_antigravity_mcp_manual_recoveries") return backendRecoveries;
      if (cmd === "confirm_antigravity_mcp_manual_recovery") {
        confirmCalls.push(args);
        return {
          path: "/tmp/mcp_config.json",
          revision: { pathKind: "global", sha256: "rev-a", exists: true },
          lockedByPreset: false,
          manualRecoveries: [],
          servers: {},
        };
      }
      return [];
    });

    renderPage();
    expect(await screen.findByTestId("antigravity-mcp-manual-recovery")).toBeInTheDocument();

    // 模拟用户核对 recA 期间，全局 store 静默拉取到了未渲染/未核对的新记录 recB（React 尚未重渲染该新条目）
    backendRecoveries = [recA, recB];
    const { setAntigravityMcpRecoveriesFromBackend } = await import("@/lib/antigravityRecovery");
    setAntigravityMcpRecoveriesFromBackend([recA, recB]);

    // 在点击确认时，只能提交用户核对时的快照键（仅 recA），绝不能把用户没见过的 recB 一并提交清除
    expect(screen.queryByText(/\.mcp_tmp_b/)).toBeNull();
    fireEvent.click(screen.getAllByRole("button", { name: /已核对并重读配置/ })[0]);
    await waitFor(() => expect(confirmCalls.length).toBe(1));
    expect(confirmCalls[0]?.expectedKeys).toEqual([
      `${recA.recoveryKey}@${recA.revisionTag}@${recA.createdAt}`,
    ]);
  });

  it("agy_r7_k09_persisted_cleanup_warnings_reload_on_mount_and_dismiss", async () => {
    const persistedPath = "/tmp/ag 测试/残余 目录/k09-skill";
    let persisted = [
      {
        extensionId: "skill-k09",
        operation: "undeploy",
        residuePath: persistedPath,
        reason: "external_modified",
        businessCommitted: true,
      },
    ];
    let dismissCalls = 0;

    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "list_enabled_tools") return [TOOL_AG];
      if (cmd === "list_presets") return [SKILL_PRESET];
      if (cmd === "list_active_presets") return [];
      if (cmd === "list_antigravity_resources") {
        return {
          appInstalled: true,
          cliInstalled: false,
          skillWrite: true,
          mcpWrite: true,
          sources: [],
        };
      }
      if (cmd === "list_antigravity_projects") return [];
      if (cmd === "check_antigravity_deployments") return [];
      if (cmd === "list_antigravity_mcp") {
        return {
          path: "/tmp/mcp_config.json",
          revision: { pathKind: "global", sha256: "rev-k09", exists: true },
          lockedByPreset: false,
          manualRecoveries: [],
          servers: {},
        };
      }
      if (cmd === "list_antigravity_mcp_manual_recoveries") return [];
      if (cmd === "list_antigravity_cleanup_warnings") return persisted;
      if (cmd === "dismiss_antigravity_cleanup_warnings") {
        dismissCalls += 1;
        persisted = [];
        return null;
      }
      return [];
    });

    renderPage();
    await waitFor(() => {
      expect(screen.getAllByTestId("cleanup-residue-path").map((el) => el.textContent)).toContain(
        persistedPath
      );
    });

    const banner = screen.getAllByTestId("antigravity-cleanup-warnings")[0];
    const dismissBtn = banner.querySelector("button")!;
    fireEvent.click(dismissBtn);
    await waitFor(() => expect(dismissCalls).toBeGreaterThanOrEqual(1));
  });

  it("agy_r8_l06_dismiss_sends_exact_warning_keys_instead_of_clearing_all", async () => {
    const warnA = {
      extensionId: "skill-l06-a",
      operation: "undeploy",
      residuePath: "/tmp/ag/l06-a",
      reason: "external_modified",
      businessCommitted: true,
    };
    const dismissArgs: Array<Record<string, unknown> | undefined> = [];

    invokeMock.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === "list_enabled_tools") return [TOOL_AG];
      if (cmd === "list_presets") return [SKILL_PRESET];
      if (cmd === "list_active_presets") return [];
      if (cmd === "list_antigravity_resources") {
        return {
          appInstalled: true,
          cliInstalled: false,
          skillWrite: true,
          mcpWrite: true,
          sources: [],
        };
      }
      if (cmd === "list_antigravity_projects") return [];
      if (cmd === "check_antigravity_deployments") return [];
      if (cmd === "list_antigravity_mcp") {
        return {
          path: "/tmp/mcp_config.json",
          revision: { pathKind: "global", sha256: "rev-l06", exists: true },
          lockedByPreset: false,
          manualRecoveries: [],
          servers: {},
        };
      }
      if (cmd === "list_antigravity_mcp_manual_recoveries") return [];
      if (cmd === "list_antigravity_cleanup_warnings") return [warnA];
      if (cmd === "dismiss_antigravity_cleanup_warnings") {
        dismissArgs.push(args);
        return null;
      }
      return [];
    });

    renderPage();
    await waitFor(() => {
      expect(screen.getAllByTestId("cleanup-residue-path").map((el) => el.textContent)).toContain(
        warnA.residuePath
      );
    });

    const banner = screen.getAllByTestId("antigravity-cleanup-warnings")[0];
    fireEvent.click(banner.querySelector("button")!);
    await waitFor(() => expect(dismissArgs.length).toBeGreaterThanOrEqual(1));
    expect(dismissArgs[0]?.keys).toEqual([
      `${warnA.extensionId}|${warnA.operation}|${warnA.residuePath}|${warnA.reason}`,
    ]);
  });
});
