import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import "@/i18n";
import { invoke } from "@tauri-apps/api/core";
import { AntigravityRemoteSettingsCard } from "@/components/settings/AntigravityRemoteSettingsCard";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

const baseStatus = {
  shared: "unset",
  sharedEnabled: false,
  statusline: "missing",
  listener: "missing",
  window: "unselected",
  peer: "unconnected",
  body: "summary",
  send: "unavailable",
  owned: false,
  supported: true,
};

it("keeps one saved official entry without requiring a live instance and manages it by URL", async () => {
  const rpc = vi.mocked(invoke);
  const old = {
    pid: 1,
    generation: 20,
    live: false,
    officialUrl: "https://antigravity.google.com/r/old",
  };
  let instances = [old];
  let failInvalid = false;
  const calls: Array<[string, Record<string, unknown> | undefined]> = [];
  rpc.mockReset();
  rpc.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
    calls.push([cmd, args]);
    if (cmd === "read_antigravity_cli_setup") return baseStatus;
    if (cmd === "read_antigravity_dev_test")
      return { buildAllowed: true, enabled: false, deviceKey: null, hostId: null, sessionId: null };
    if (cmd === "list_antigravity_instances") return instances;
    if (cmd === "open_antigravity_official") return undefined;
    if (cmd === "change_antigravity_target") {
      if (failInvalid) throw "invalid";
      const url = args?.url as string | null;
      instances = url ? [{ ...old, officialUrl: url.replace(/\?.*$/, "") }] : [];
      return undefined;
    }
    return undefined;
  });
  render(<AntigravityRemoteSettingsCard />);
  fireEvent.click(screen.getByTestId("tool-config-header-antigravity"));
  expect(screen.queryByRole("combobox")).toBeNull();
  // 已保存地址默认简洁呈现，编辑时才展开完整输入框。
  expect(await screen.findByText("https://antigravity.google.com/r/old")).toBeInTheDocument();
  expect(screen.getByText("Antigravity App official entry")).toBeInTheDocument();
  expect(screen.queryByLabelText("Official instance link")).toBeNull();

  fireEvent.click(screen.getByText("Open official page"));
  await waitFor(() =>
    expect(calls.some(([cmd]) => cmd === "open_antigravity_official")).toBe(true)
  );

  fireEvent.click(screen.getByText("Edit"));
  const input = await screen.findByLabelText("Official instance link");
  const draft = "https://antigravity.google.com/r/new?p=c%2Fchat";
  fireEvent.change(input, { target: { value: draft } });
  fireEvent.click(screen.getByText("Save link"));
  await waitFor(() =>
    expect(calls).toContainEqual([
      "change_antigravity_target",
      { pid: 1, generation: 20, url: draft },
    ])
  );
  await waitFor(() =>
    expect(screen.getByText("https://antigravity.google.com/r/new")).toBeInTheDocument()
  );
  expect(screen.queryByLabelText("Official instance link")).toBeNull();

  fireEvent.click(screen.getByText("Edit"));
  failInvalid = true;
  fireEvent.change(screen.getByLabelText("Official instance link"), {
    target: { value: "https://example.com/r/new" },
  });
  fireEvent.click(screen.getByText("Save link"));
  expect(await screen.findByRole("alert")).toHaveTextContent(
    "Enter a valid official Antigravity instance link"
  );
  failInvalid = false;

  fireEvent.click(screen.getByText("Remove link"));
  await waitFor(() =>
    expect(calls).toContainEqual([
      "change_antigravity_target",
      { pid: 1, generation: 20, url: null },
    ])
  );
  await waitFor(() => expect(screen.getByText("No official link saved.")).toBeInTheDocument());
  expect(screen.getByText("Remove link")).toBeDisabled();
  expect(screen.getByText("Open official page")).toBeDisabled();
});

it("shows one unified takeover state derived from a single backend source and no technical controls", async () => {
  const rpc = vi.mocked(invoke);
  rpc.mockReset();
  rpc.mockImplementation(async (cmd: string) => {
    if (cmd === "read_antigravity_cli_setup")
      return {
        ...baseStatus,
        shared: "auto-start",
        sharedEnabled: true,
        statusline: "managed",
        listener: "present",
        window: "verified",
        peer: "connected",
        body: "readable",
        send: "dev_test",
        owned: true,
      };
    if (cmd === "read_antigravity_dev_test")
      return { buildAllowed: true, enabled: false, deviceKey: null, hostId: null, sessionId: null };
    if (cmd === "list_antigravity_instances") return [];
    return undefined;
  });
  render(<AntigravityRemoteSettingsCard />);
  fireEvent.click(screen.getByTestId("tool-config-header-antigravity"));
  await waitFor(() => expect(screen.getByTestId("agy-takeover-state")).toHaveTextContent("Ready"));
  // 日常界面不展示 PID/SID/窗口列表/连接核对/监听器版本/状态行技术诊断。
  expect(screen.queryByText("List CLI windows")).toBeNull();
  expect(screen.queryByLabelText("CLI window")).toBeNull();
  expect(screen.queryByText("Check connection")).toBeNull();
  expect(screen.queryByText(/PID/)).toBeNull();
  expect(screen.queryByText(/listener/i)).toBeNull();
  expect(screen.queryByText(/status ?line/i)).toBeNull();
  // 同一状态只有一个来源与一个开关。
  expect(screen.getAllByTestId("agy-takeover-state")).toHaveLength(1);
  expect(screen.getAllByRole("switch")).toHaveLength(2);
});

it("one-time enable configures CLI channels and restore restores owned config", async () => {
  const rpc = vi.mocked(invoke);
  rpc.mockReset();
  let configured = false;
  const calls: Array<[string, Record<string, unknown> | undefined]> = [];
  rpc.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
    calls.push([cmd, args]);
    if (cmd === "read_antigravity_cli_setup")
      return configured
        ? {
            ...baseStatus,
            shared: "auto-start",
            sharedEnabled: true,
            statusline: "managed",
            listener: "present",
            window: "verified",
            peer: "connected",
            body: "readable",
            send: "dev_test",
            owned: true,
          }
        : baseStatus;
    if (cmd === "read_antigravity_dev_test")
      return { buildAllowed: true, enabled: false, deviceKey: null, hostId: null, sessionId: null };
    if (cmd === "list_antigravity_instances") return [];
    if (cmd === "configure_antigravity_cli") {
      configured = true;
      return {
        shared: "auto-start",
        sharedOutcome: "enabled",
        sharedState: "auto-start",
        hookState: "managed",
        statuslineState: "managed",
        hookOutcome: "installed",
        statuslineOutcome: "installed",
        statusline: "managed",
        listener: "present",
        statuslineSnapshot: "saved",
      };
    }
    if (cmd === "restore_antigravity_cli_config") {
      configured = false;
      return {
        shared: "unset",
        sharedOutcome: "restored",
        hookState: "missing",
        statuslineState: "missing",
        hookRemoved: 1,
        statuslineRemoved: true,
        statuslineOutcome: "removed",
      };
    }
    return undefined;
  });
  render(<AntigravityRemoteSettingsCard />);
  fireEvent.click(screen.getByTestId("tool-config-header-antigravity"));
  const toggle = await screen.findByRole("switch", {
    name: "Antigravity CLI original window takeover",
  });
  expect(toggle).not.toBeChecked();
  fireEvent.click(toggle);
  await waitFor(() =>
    expect(calls.some(([cmd]) => cmd === "configure_antigravity_cli")).toBe(true)
  );
  await waitFor(() => expect(screen.getByTestId("agy-takeover-state")).toHaveTextContent("Ready"));
  fireEvent.click(screen.getByText("Restore original config"));
  await waitFor(() =>
    expect(calls.some(([cmd]) => cmd === "restore_antigravity_cli_config")).toBe(true)
  );
  await waitFor(() => expect(screen.getByTestId("agy-takeover-state")).toHaveTextContent("Off"));
});

it("dev-test is a single debug-only switch scoped by the desktop without per-window inputs", async () => {
  const rpc = vi.mocked(invoke);
  rpc.mockReset();
  const calls: Array<[string, Record<string, unknown> | undefined]> = [];
  rpc.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
    calls.push([cmd, args]);
    if (cmd === "read_antigravity_cli_setup") return baseStatus;
    if (cmd === "read_antigravity_dev_test")
      return { buildAllowed: true, enabled: false, deviceKey: null, hostId: null, sessionId: null };
    if (cmd === "list_antigravity_instances") return [];
    if (cmd === "remote_devices")
      return [{ id: "dev-1", name: "Phone", firstPairedAt: 1, lastSeenAt: 2, online: true }];
    if (cmd === "set_antigravity_dev_test")
      return {
        buildAllowed: true,
        enabled: Boolean(args?.enabled),
        deviceKey: "dev-1",
        hostId: "h",
        sessionId: "",
      };
    return undefined;
  });
  render(<AntigravityRemoteSettingsCard />);
  fireEvent.click(screen.getByTestId("tool-config-header-antigravity"));
  const dev = await screen.findByRole("switch", { name: "Allow remote send dev-test" });
  expect(screen.queryByLabelText(/session/i)).toBeNull();
  // R4 Task 07：不再默认选中第一台设备；须用户显式选择设备后才开启，不静默开放主机范围。
  fireEvent.click(dev);
  await waitFor(() =>
    expect(screen.getByText("Choose a paired device first.")).toBeInTheDocument()
  );
  expect(calls.some(([cmd]) => cmd === "set_antigravity_dev_test")).toBe(false);
  const select = await screen.findByLabelText("Dev-test device");
  fireEvent.change(select, { target: { value: "dev-1" } });
  fireEvent.click(dev);
  await waitFor(() =>
    expect(calls).toContainEqual([
      "set_antigravity_dev_test",
      { enabled: true, sessionId: "", deviceId: "dev-1", allowHostWide: false },
    ])
  );
});

it("hides dev-test switch on release builds", async () => {
  const rpc = vi.mocked(invoke);
  rpc.mockReset();
  rpc.mockImplementation(async (cmd: string) => {
    if (cmd === "read_antigravity_cli_setup") return baseStatus;
    if (cmd === "read_antigravity_dev_test")
      return {
        buildAllowed: false,
        enabled: false,
        deviceKey: null,
        hostId: null,
        sessionId: null,
      };
    if (cmd === "list_antigravity_instances") return [];
    return undefined;
  });
  render(<AntigravityRemoteSettingsCard />);
  fireEvent.click(screen.getByTestId("tool-config-header-antigravity"));
  await waitFor(() => expect(screen.getByTestId("agy-takeover-state")).toHaveTextContent("Off"));
  expect(screen.queryByRole("switch", { name: "Allow remote send dev-test" })).toBeNull();
});

it("shows action-needed state without exposing internal diagnostics", async () => {
  const rpc = vi.mocked(invoke);
  rpc.mockReset();
  rpc.mockImplementation(async (cmd: string) => {
    if (cmd === "read_antigravity_cli_setup")
      return {
        ...baseStatus,
        shared: "auto-start",
        sharedEnabled: true,
        statusline: "missing",
        listener: "versionMismatch",
        owned: true,
      };
    if (cmd === "read_antigravity_dev_test")
      return { buildAllowed: true, enabled: false, deviceKey: null, hostId: null, sessionId: null };
    if (cmd === "list_antigravity_instances") return [];
    return undefined;
  });
  render(<AntigravityRemoteSettingsCard />);
  fireEvent.click(screen.getByTestId("tool-config-header-antigravity"));
  await waitFor(() =>
    expect(screen.getByTestId("agy-takeover-state")).toHaveTextContent("Enabled")
  );
  expect(screen.queryByText(/version mismatch/i)).toBeNull();
  expect(screen.getByText("Takeover configuration is incomplete")).toBeInTheDocument();
  expect(screen.getByTestId("agy-repair-config")).toBeInTheDocument();
});
