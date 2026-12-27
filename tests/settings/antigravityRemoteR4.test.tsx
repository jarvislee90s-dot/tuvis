import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import "@/i18n";
import { invoke } from "@tauri-apps/api/core";
import { AntigravityRemoteSettingsCard } from "@/components/settings/AntigravityRemoteSettingsCard";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

afterEach(() => {
  cleanup();
});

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

const pairedDevices = [
  { id: "dev-1", name: "Phone 1", firstPairedAt: 1, lastSeenAt: 2, online: true },
  { id: "dev-2", name: "Phone 2", firstPairedAt: 3, lastSeenAt: 4, online: false },
];

function mockInvoke(handler: (cmd: string, args?: Record<string, unknown>) => unknown) {
  const rpc = vi.mocked(invoke);
  rpc.mockReset();
  rpc.mockImplementation(async (cmd: string, args?: Record<string, unknown>) =>
    handler(cmd, args as Record<string, unknown> | undefined)
  );
  return rpc;
}

function renderExpandedCard() {
  render(<AntigravityRemoteSettingsCard />);
  fireEvent.click(screen.getByTestId("tool-config-header-antigravity"));
}

it("agy_r4_shared_auto_start_alone_does_not_check_takeover_switch", async () => {
  mockInvoke((cmd) => {
    if (cmd === "read_antigravity_cli_setup")
      return {
        ...baseStatus,
        shared: "auto-start",
        sharedEnabled: true,
        takeoverEnabled: false,
        statusline: "missing",
        listener: "present",
        configIntegrity: "incomplete",
        window: "unselected",
        peer: "unconnected",
        body: "summary",
        send: "unavailable",
        owned: false,
      };
    if (cmd === "read_antigravity_dev_test")
      return {
        buildAllowed: true,
        enabled: true,
        deviceKey: "dev-1",
        hostId: "host-1",
        sessionId: "",
      };
    if (cmd === "list_antigravity_instances") return [];
    if (cmd === "remote_devices") return pairedDevices;
    return undefined;
  });

  renderExpandedCard();

  const toggle = await screen.findByRole("switch", {
    name: "Antigravity CLI original window takeover",
  });
  await waitFor(() => expect(toggle).not.toBeChecked());
  const stateEl = screen.getByTestId("agy-takeover-state");
  expect(stateEl.textContent?.trim()).toBe("Off");
  expect(screen.queryByTestId("agy-repair-config")).toBeNull();
});

it("agy_r4_explicit_takeover_enabled_with_missing_statusline_shows_repair_without_closing_first", async () => {
  let repaired = false;
  const calls: Array<[string, Record<string, unknown> | undefined]> = [];
  mockInvoke((cmd, args) => {
    calls.push([cmd, args]);
    if (cmd === "read_antigravity_cli_setup")
      return repaired
        ? {
            ...baseStatus,
            shared: "auto-start",
            sharedEnabled: true,
            takeoverEnabled: true,
            configIntegrity: "complete",
            statusline: "managed",
            listener: "present",
            window: "verified",
            peer: "connected",
            body: "readable",
            send: "dev_test",
            owned: true,
          }
        : {
            ...baseStatus,
            shared: "auto-start",
            sharedEnabled: true,
            takeoverEnabled: true,
            configIntegrity: "incomplete",
            statusline: "missing",
            listener: "present",
            window: "unselected",
            peer: "unconnected",
            body: "summary",
            send: "unavailable",
            owned: true,
          };
    if (cmd === "read_antigravity_dev_test")
      return { buildAllowed: true, enabled: true, deviceKey: "dev-1", hostId: "h", sessionId: "" };
    if (cmd === "list_antigravity_instances") return [];
    if (cmd === "remote_devices") return pairedDevices;
    if (cmd === "repair_antigravity_cli_config") {
      repaired = true;
      return {
        cliOk: true,
        shared: "auto-start",
        sharedOutcome: "preserved",
        hookState: "managed",
        statuslineState: "managed",
        listener: "present",
        statuslineSnapshot: "saved",
        configIntegrity: "complete",
        repaired: true,
      };
    }
    return undefined;
  });

  renderExpandedCard();

  const toggle = await screen.findByRole("switch", {
    name: "Antigravity CLI original window takeover",
  });
  await waitFor(() => expect(toggle).toBeChecked());

  const repairBtn = await screen.findByTestId("agy-repair-config");
  expect(repairBtn).toBeEnabled();
  expect(screen.getByText("Takeover configuration is incomplete")).toBeInTheDocument();
  expect(screen.queryByText(/Turn CLI remote takeover off and on again/i)).toBeNull();

  fireEvent.click(repairBtn);

  await waitFor(() =>
    expect(calls.some(([cmd]) => cmd === "repair_antigravity_cli_config")).toBe(true)
  );
  expect(calls.some(([cmd]) => cmd === "restore_antigravity_cli_config")).toBe(false);
  expect(calls.some(([cmd]) => cmd === "configure_antigravity_cli")).toBe(false);

  await waitFor(() => expect(screen.getByTestId("agy-takeover-state")).toHaveTextContent("Ready"));
  expect(
    screen.getByRole("switch", { name: "Antigravity CLI original window takeover" })
  ).toBeChecked();
});

it("agy_r4_repair_reports_failure_when_snapshot_or_repaired_flag_failed", async () => {
  const validShape = {
    cliOk: true,
    shared: "auto-start",
    sharedOutcome: "preserved",
    hookState: "managed",
    statuslineState: "managed",
    listener: "present",
    statuslineSnapshot: "saved",
    configIntegrity: "complete",
    repaired: true,
  };
  const failureResults = [
    {
      ...validShape,
      repaired: false,
      statuslineSnapshot: "failed",
      configIntegrity: "complete",
      statuslineState: "managed",
      hookState: "managed",
    },
    {
      ...validShape,
      repaired: true,
      statuslineSnapshot: "failed",
      configIntegrity: "complete",
      statuslineState: "managed",
      hookState: "managed",
    },
  ];

  for (const result of failureResults) {
    mockInvoke((cmd) => {
      if (cmd === "read_antigravity_cli_setup")
        return {
          ...baseStatus,
          shared: "auto-start",
          sharedEnabled: true,
          takeoverEnabled: true,
          configIntegrity: "incomplete",
          statusline: "missing",
          listener: "present",
          window: "unselected",
          peer: "unconnected",
          body: "summary",
          send: "unavailable",
          owned: true,
        };
      if (cmd === "read_antigravity_dev_test")
        return {
          buildAllowed: true,
          enabled: true,
          deviceKey: "dev-1",
          hostId: "h",
          sessionId: "",
        };
      if (cmd === "list_antigravity_instances") return [];
      if (cmd === "remote_devices") return pairedDevices;
      if (cmd === "repair_antigravity_cli_config") return result;
      return undefined;
    });

    renderExpandedCard();
    const repairBtn = await screen.findByTestId("agy-repair-config");
    fireEvent.click(repairBtn);

    await waitFor(() =>
      expect(screen.getByRole("status")).toHaveTextContent("Action failed. Try again.")
    );
    expect(screen.queryByText("Configuration complete")).toBeNull();
    cleanup();
  }
});

it("agy_r4_desktop_takeover_state_matrix_labels", async () => {
  const cases: Array<{
    label: string;
    status: Record<string, unknown>;
    checked: boolean;
    expectedText: string;
  }> = [
    {
      label: "official auto-start without explicit takeover intent stays Off",
      status: {
        ...baseStatus,
        shared: "auto-start",
        sharedEnabled: true,
        takeoverEnabled: false,
        configIntegrity: "incomplete",
      },
      checked: false,
      expectedText: "Off",
    },
    {
      label: "configured but CLI window not started yet shows Configured",
      status: {
        ...baseStatus,
        shared: "auto-start",
        sharedEnabled: true,
        takeoverEnabled: true,
        configIntegrity: "complete",
        statusline: "managed",
        listener: "present",
        window: "unselected",
        peer: "unconnected",
        body: "summary",
        sendReason: "not_checked",
        owned: true,
      },
      checked: true,
      expectedText: "Configured",
    },
    {
      label: "new window waiting for identity frame shows Connecting",
      status: {
        ...baseStatus,
        shared: "auto-start",
        sharedEnabled: true,
        takeoverEnabled: true,
        configIntegrity: "complete",
        statusline: "managed",
        listener: "present",
        window: "unverified",
        peer: "unconnected",
        body: "summary",
        sendReason: "frame_waiting",
        owned: true,
      },
      checked: true,
      expectedText: "Connecting",
    },
    {
      label: "verified identity and readable body shows Ready",
      status: {
        ...baseStatus,
        shared: "auto-start",
        sharedEnabled: true,
        takeoverEnabled: true,
        configIntegrity: "complete",
        statusline: "managed",
        listener: "present",
        window: "verified",
        peer: "connected",
        body: "readable",
        send: "dev_test",
        owned: true,
      },
      checked: true,
      expectedText: "Ready",
    },
    {
      label: "revoked takeover (attach + verified window but takeoverEnabled false) shows Off",
      status: {
        ...baseStatus,
        shared: "attach",
        sharedEnabled: true,
        takeoverEnabled: false,
        configIntegrity: "complete",
        statusline: "managed",
        listener: "present",
        window: "verified",
        peer: "connected",
        body: "readable",
        owned: true,
      },
      checked: false,
      expectedText: "Off",
    },
  ];

  for (const tc of cases) {
    mockInvoke((cmd) => {
      if (cmd === "read_antigravity_cli_setup") return tc.status;
      if (cmd === "read_antigravity_dev_test")
        return {
          buildAllowed: true,
          enabled: false,
          deviceKey: null,
          hostId: null,
          sessionId: null,
        };
      if (cmd === "list_antigravity_instances") return [];
      if (cmd === "remote_devices") return pairedDevices;
      return undefined;
    });

    renderExpandedCard();
    const toggle = await screen.findByRole("switch", {
      name: "Antigravity CLI original window takeover",
    });
    await waitFor(() =>
      expect(screen.getByTestId("agy-takeover-state").textContent?.trim()).toBe(tc.expectedText)
    );
    if (tc.checked) {
      expect(toggle, tc.label).toBeChecked();
    } else {
      expect(toggle, tc.label).not.toBeChecked();
    }
    expect(screen.getByTestId("agy-takeover-state").textContent?.trim()).toBe(tc.expectedText);
    cleanup();
  }
});
