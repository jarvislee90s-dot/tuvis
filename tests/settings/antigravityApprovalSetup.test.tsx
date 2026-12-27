import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import i18n from "@/i18n";
import { AntigravityRemoteSettingsCard } from "@/components/settings/AntigravityRemoteSettingsCard";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.resetAllMocks();
});

async function openCard(
  approval: () => unknown,
  devices = [{ id: "paired", name: "Test phone", firstPairedAt: 1731000000000 }],
  supported: unknown = true
) {
  let current: unknown;

  await i18n.changeLanguage("en");
  vi.mocked(invoke).mockImplementation(async (cmd, args) => {
    if (cmd === "read_antigravity_cli_setup")
      return { supported, statusline: "managed", listener: "present", takeoverEnabled: true };
    if (cmd === "read_antigravity_dev_test")
      return { buildAllowed: true, enabled: true, hostWide: true };
    if (cmd === "remote_devices") return devices;
    if (cmd === "list_antigravity_instances") return [];
    if (cmd === "read_antigravity_approval") return current ?? approval();
    if (cmd === "change_antigravity_approval") {
      const action = (args as { action: string }).action;
      current =
        action === "clear"
          ? off
          : {
              ...off,
              stage: action === "enable" ? "pending" : "confirmed",
              deviceId: "paired",
              fileName: "demo.txt",
              revision: "rev1",
            };
      return current;
    }
    throw Error(cmd);
  });
  render(<AntigravityRemoteSettingsCard />);
  await act(async () => {
    fireEvent.click(screen.getByTestId("tool-config-header-antigravity"));
  });
}
const off = { buildAllowed: true, stage: "off", revision: null };
const writes = () =>
  vi
    .mocked(invoke)
    .mock.calls.filter(([name]) => name.startsWith("change_") || name.startsWith("set_"));

it("agy_r6_ap03_approval_is_independent_and_requires_paired_device_and_confirmation", async () => {
  await openCard(() => off);
  const panel = within(screen.getByTestId("agy-approval"));
  expect(writes()).toEqual([]);
  expect(panel.queryByRole("combobox")).toBeNull();
  fireEvent.click(panel.getByRole("button", { name: "Set up approvals" }));
  const select = panel.getByRole("combobox");
  expect(select).toHaveValue("");
  expect(within(select).getAllByRole("option")).toHaveLength(2);
  const enable = panel.getByRole("button", { name: "Choose test file and enable" });
  expect(enable).toBeDisabled();
  fireEvent.change(select, { target: { value: "paired" } });
  await act(async () => {
    fireEvent.click(enable);
  });
  expect(writes()).toEqual([
    ["change_antigravity_approval", { action: "enable", deviceId: "paired", revision: null }],
  ]);
  expect(panel.getByText(/demo.txt/)).toHaveTextContent("Test phone");
  expect(panel.getByText(/\/hooks/)).toBeInTheDocument();
  await act(async () => {
    fireEvent.click(panel.getByRole("button", { name: "I checked the test environment" }));
  });
  expect(writes().at(-1)).toEqual([
    "change_antigravity_approval",
    { action: "confirm", deviceId: null, revision: "rev1" },
  ]);
  expect(panel.queryByText(/\/hooks/)).toBeNull();
  await act(async () => {
    fireEvent.click(panel.getByRole("button", { name: "Revoke and remove" }));
  });
  expect(writes().at(-1)).toEqual([
    "change_antigravity_approval",
    { action: "clear", deviceId: null, revision: "rev1" },
  ]);
  expect(panel.getByRole("button", { name: "Set up approvals" })).toBeInTheDocument();
});

it("agy_r6_ap03_unavailable_or_release_never_enables_or_exposes_configuration", async () => {
  await openCard(() => ({ ...off, buildAllowed: false }));
  expect(screen.queryByTestId("agy-approval")).toBeNull();
  expect(writes()).toEqual([]);
  cleanup();
  await openCard(() => Promise.reject("sensitive path /Users/never-print"));
  expect(screen.getByRole("switch", { name: "Allow remote send dev-test" })).toBeChecked();
  expect(screen.queryByText(/never-print/)).toBeNull();
  expect(screen.queryByRole("button", { name: "Set up approvals" })).toBeNull();
  expect(screen.getByTestId("agy-approval-error")).toBeInTheDocument();
});

it("agy_r6_ap03_revoke_discards_late_confirmation_state", async () => {
  const old = {
    ...off,
    stage: "pending",
    deviceId: "paired",
    fileName: "demo.txt",
    revision: "old",
  };
  let finish!: (value: unknown) => void;
  let count = 0;
  await openCard(() =>
    ++count === 1
      ? old
      : new Promise((resolve) => {
          finish = resolve;
        })
  );
  const panel = within(screen.getByTestId("agy-approval"));
  await act(async () => {
    fireEvent.focus(window);
  });
  await act(async () => {
    fireEvent.click(panel.getByRole("button", { name: "Revoke and remove" }));
  });
  expect(writes()).toEqual([
    ["change_antigravity_approval", { action: "clear", deviceId: null, revision: "old" }],
  ]);
  await act(async () => {
    finish(old);
  });
  expect(panel.queryByText(/demo.txt/)).toBeNull();
  expect(panel.queryByRole("button", { name: "I checked the test environment" })).toBeNull();
  expect(panel.getByRole("button", { name: "Set up approvals" })).toBeInTheDocument();
});

it.each(["timeout", "failed"])("agy_r6_ap03_clear_survives_prior_read_%s", async (mode) => {
  vi.useFakeTimers();
  let n = 0;
  const pending = {
    ...off,
    stage: "pending",
    revision: "old",
    deviceId: "paired",
    fileName: "demo.txt",
  };
  await openCard(() =>
    ++n === 1 ? pending : mode === "failed" ? Promise.reject("lost") : new Promise(() => {})
  );
  await act(async () => {
    fireEvent.focus(window);
  });
  if (mode === "failed") expect(screen.getByTestId("agy-approval-error")).toBeInTheDocument();
  await act(async () => {
    fireEvent.click(screen.getByRole("button", { name: "Revoke and remove" }));
  });
  if (mode === "timeout")
    await act(async () => {
      vi.advanceTimersByTime(10001);
    });
  expect(screen.queryByTestId("agy-approval-error")).toBeNull();
  expect(screen.getByRole("button", { name: "Set up approvals" })).toBeInTheDocument();
});

it.each(["", "Phone"])("agy_r6_ap03_same_name_distinguishes_devices_%s", async (name) => {
  await openCard(
    () => off,
    [
      { id: "secret-123", name, firstPairedAt: 1710000000000 },
      { id: "paired", name, firstPairedAt: 1731000000000 },
    ]
  );
  const panel = within(screen.getByTestId("agy-approval"));
  fireEvent.click(panel.getByRole("button", { name: "Set up approvals" }));
  const select = panel.getByRole("combobox");
  const [, a, b] = within(select).getAllByRole("option");
  const chosen = b.textContent!;
  expect(a.textContent).not.toEqual(chosen);
  expect(a.textContent).not.toContain("secret-123");
  expect(chosen).toMatch(/2024/);
  fireEvent.change(select, { target: { value: "paired" } });
  await act(async () => {
    fireEvent.click(panel.getByRole("button", { name: "Choose test file and enable" }));
  });
  expect(panel.getByText(/demo.txt/)).toHaveTextContent(chosen);
});

it("agy_r6_ap03_requires_rename_if_even_the_pairing_times_collide", async () => {
  const firstPairedAt = 1731000000000;
  await openCard(
    () => off,
    [
      { id: "other-pair", name: "Phone", firstPairedAt },
      { id: "paired", name: "Phone", firstPairedAt },
    ]
  );
  const panel = within(screen.getByTestId("agy-approval"));
  fireEvent.click(panel.getByRole("button", { name: "Set up approvals" }));
  const [, a, b] = within(panel.getByRole("combobox")).getAllByRole("option");
  expect(a).toBeDisabled();
  expect(b).toBeDisabled();
  expect(panel.getByRole("alert")).toHaveTextContent("Rename devices");
  expect(writes()).toEqual([]);
});

it.each([false, null, "true"])(
  "agy_r6_ap05_unsupported_desktop_never_reads_approval_%s",
  async (supported) => {
    await openCard(() => off, undefined, supported);
    await act(async () => {
      fireEvent.focus(window);
    });
    expect(
      vi.mocked(invoke).mock.calls.some(([name]) => name === "read_antigravity_approval")
    ).toBe(false);
    expect(screen.queryByTestId("agy-approval")).toBeNull();
    expect(screen.queryByTestId("agy-approval-error")).toBeNull();
    expect(writes()).toEqual([]);
  }
);
it("agy_r6_ap05_approval_discloses_scope_before_setup", async () => {
  await openCard(() => off);
  const panel = within(screen.getByTestId("agy-approval"));
  fireEvent.click(panel.getByRole("button", { name: "Set up approvals" }));
  expect(panel.getByText(/test account/)).toHaveTextContent(/requires.*window.*record/i);
  expect(panel.getByText(/test account/)).toHaveTextContent(
    /one-time phone decisions.*isolated test builds.*simulated CLI/i
  );
});
