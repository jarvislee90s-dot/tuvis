import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import i18n from "@/i18n";
import type { AgyCliSetupStatus } from "@/lib/api/antigravity";
import { AntigravityRemoteSettingsCard } from "@/components/settings/AntigravityRemoteSettingsCard";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
afterEach(() => {
  cleanup();
  vi.resetAllMocks();
});

const phone = { id: "private-key-1", name: "Phone", firstPairedAt: 1731000000000 };
const other = { id: "private-key-2", name: "Phone", firstPairedAt: 1741000000000 };
const unnamed = { id: "private-key-3", name: "", firstPairedAt: 1741000000000 };
const tablet = { id: "private-key-4", name: "Tablet", firstPairedAt: 1741000000000 };
const collision = { ...other, firstPairedAt: phone.firstPairedAt };

const setup = {
  takeoverEnabled: true,
  shared: "attach",
  sharedEnabled: true,
  statusline: "managed",
  listener: "present",
  window: "verified",
  peer: "connected",
  body: "readable",
  send: "dev_test",
  owned: true,
} satisfies Omit<AgyCliSetupStatus, "supported">;
const supportedSetup = { ...setup, supported: true } satisfies AgyCliSetupStatus;

async function open(
  devices: (typeof phone)[],
  {
    active,
    invalid = false,
    pending = false,
    cliSetup = supportedSetup,
  }: {
    active?: string;
    invalid?: boolean;
    pending?: boolean;
    cliSetup?: typeof setup & { supported?: boolean };
  } = {}
) {
  await i18n.changeLanguage("en");
  let grant = {
    buildAllowed: true,
    enabled: !!active && !invalid,
    deviceInvalid: invalid,
    deviceId: active ?? null,
    hostWide: false,
  };
  let list = devices;
  const writes: unknown[] = [];
  const approvalWrites: unknown[] = [];
  let approvalDevice = pending ? active : undefined;
  vi.mocked(invoke).mockImplementation(async (cmd, args) => {
    if (cmd === "remote_devices") return list;
    if (cmd === "read_antigravity_cli_setup") return cliSetup;
    if (cmd === "list_antigravity_instances") return [];
    if (cmd === "read_antigravity_dev_test") return grant;
    if (cmd === "read_antigravity_approval")
      return approvalDevice
        ? {
            buildAllowed: true,
            stage: "pending",
            revision: "active",
            deviceId: approvalDevice,
            fileName: "demo.txt",
          }
        : { buildAllowed: true, stage: "off", revision: null };
    if (cmd === "change_antigravity_approval") {
      approvalWrites.push(args);
      const { action, deviceId } = args as { action: string; deviceId: string };
      approvalDevice = action === "enable" ? deviceId : undefined;
      return null;
    }
    if (cmd === "set_antigravity_dev_test") {
      writes.push(args);
      const { enabled, deviceId, allowHostWide } = args as {
        enabled: boolean;
        deviceId: string | null;
        allowHostWide: boolean;
      };
      grant = {
        buildAllowed: true,
        enabled,
        deviceId,
        deviceInvalid: false,
        hostWide: allowHostWide,
      };
      return grant;
    }
    throw Error(cmd);
  });
  render(<AntigravityRemoteSettingsCard />);
  await act(async () => {
    fireEvent.click(screen.getByTestId("tool-config-header-antigravity"));
  });
  const send = screen.getByLabelText("Dev-test device") as HTMLSelectElement;
  const toggle = screen.getByRole("switch", { name: "Allow remote send dev-test" });
  const refresh = async (next: typeof list) => {
    list = next;
    await act(async () => {
      fireEvent.focus(window);
    });
  };
  const click = async () => {
    await act(async () => {
      fireEvent.click(toggle);
    });
  };
  return { send, toggle, writes, approvalWrites, refresh, click };
}

it.each([
  ["missing", setup],
  ["false", { ...setup, supported: false }],
] as const)(
  "q1 supported %s keeps device selection independent of approvals",
  async (_, cliSetup) => {
    const { send, click, writes, refresh } = await open([phone, tablet], { cliSetup });
    await refresh([phone, tablet]);
    fireEvent.change(send, { target: { value: tablet.id } });
    await click();
    expect(send).toHaveValue(tablet.id);
    expect(writes).toEqual([
      { enabled: true, deviceId: tablet.id, allowHostWide: false, sessionId: "" },
    ]);
    expect(screen.queryByTestId("agy-approval")).toBeNull();
    expect(screen.queryByTestId("agy-approval-error")).toBeNull();
    expect(
      vi.mocked(invoke).mock.calls.filter(([cmd]) => cmd.endsWith("_antigravity_approval"))
    ).toEqual([]);
  }
);

it("q1 both selectors have the same short unique and disambiguated labels, including after send is enabled", async () => {
  const { send, toggle, writes, click } = await open([phone, other, unnamed, tablet]);
  fireEvent.click(screen.getByRole("button", { name: "Set up approvals" }));
  const approval = screen.getByLabelText("Approval device");
  const labels = (select: HTMLElement) =>
    within(select)
      .getAllByRole("option")
      .map((o) => o.textContent);
  const names = labels(send).slice(1, -1);
  expect(names).toEqual(labels(approval).slice(1));
  expect(names).toEqual([
    expect.stringMatching(/Phone .*2024/),
    expect.stringMatching(/Phone .*2025/),
    expect.stringMatching(/Unnamed device .*2025/),
    "Tablet",
  ]);
  expect(document.body.textContent).not.toContain("private-key");
  fireEvent.change(send, { target: { value: other.id } });
  await click();
  expect(toggle).toBeChecked();
  expect(send).toBeDisabled();
  expect(send.selectedOptions[0].textContent).toEqual(names[1]);
  expect(writes).toEqual([
    { enabled: true, deviceId: other.id, allowHostWide: false, sessionId: "" },
  ]);
  expect(approval).toHaveValue("");
});

it.each(["collision", "gone"])(
  "q1 refreshed %s blocks a stale send draft without selecting another device",
  async (mode) => {
    const { send, toggle, writes, refresh, click } = await open([phone, other]);
    fireEvent.change(send, { target: { value: phone.id } });
    await refresh(mode === "collision" ? [phone, collision] : [other]);
    expect(toggle).toBeDisabled();
    await click();
    expect(writes).toEqual([]);
    expect(send).toHaveValue("");
    fireEvent.change(send, { target: { value: "__all__" } });
    await click();
    expect(writes).toEqual([{ enabled: true, deviceId: null, allowHostWide: true, sessionId: "" }]);
  }
);

it("q1 a grant stays revocable after a name collision and is never widened", async () => {
  const { send, toggle, refresh, click, writes } = await open([phone, other], { active: phone.id });
  expect(send.selectedOptions[0].textContent).toMatch(/2024/);
  await refresh([phone, collision]);
  expect(toggle).toBeChecked();
  expect(toggle).toBeEnabled();
  await click();
  expect(writes).toEqual([{ enabled: false, deviceId: null, allowHostWide: false, sessionId: "" }]);
  expect(toggle).not.toBeChecked();
  expect(toggle).toBeDisabled();
  const [, a, b] = within(send).getAllByRole("option");
  expect(a).toBeDisabled();
  expect(b).toBeDisabled();
  expect(send).toHaveValue("");
  expect(screen.getByText(/Rename devices/)).toBeInTheDocument();
});

it("q1 a paired row that the grant reader marks expired cannot be resubmitted", async () => {
  const { send, toggle, click, writes } = await open([phone, tablet], {
    active: phone.id,
    invalid: true,
  });
  expect(screen.getByTestId("agy-dev-invalid")).toBeInTheDocument();
  expect(toggle).toBeDisabled();
  expect(send).toHaveValue("");
  expect(within(send).getByRole("option", { name: "Phone" })).toBeDisabled();
  await click();
  expect(writes).toEqual([]);
  fireEvent.change(send, { target: { value: tablet.id } });
  await click();
  expect(writes).toEqual([
    { enabled: true, deviceId: tablet.id, allowHostWide: false, sessionId: "" },
  ]);
});

it.each(["zh", "en"])(
  "q1 %s reserved scope labels identify a single phone without silently widening the grant",
  async (language) => {
    const placeholder = i18n.t("antigravityRemote.takeover.selectDevice", { lng: language });
    const all = i18n.t("antigravityRemote.takeover.devAllDevices", { lng: language });
    const { send, click, writes, approvalWrites } = await open([
      { ...phone, name: placeholder },
      { ...other, name: all },
    ]);
    await act(async () => {
      await i18n.changeLanguage(language);
    });
    const panel = within(screen.getByTestId("agy-approval"));
    fireEvent.click(
      panel.getByRole("button", { name: i18n.t("antigravityRemote.approval.setup") })
    );
    const approval = panel.getByRole("combobox");
    const [empty, first, second, wide] = Array.from(send.options);
    expect(empty.textContent).toEqual(placeholder);
    expect(wide.textContent).toEqual(all);
    expect(first.textContent).toContain("2024");
    expect(second.textContent).toContain("2025");
    expect(
      within(approval)
        .getAllByRole("option")
        .map((o) => o.textContent)
    ).toEqual([placeholder, first.textContent, second.textContent]);
    fireEvent.change(send, { target: { value: second.value } });
    await click();
    expect(writes).toEqual([
      { enabled: true, deviceId: other.id, allowHostWide: false, sessionId: "" },
    ]);
    await click();
    fireEvent.change(send, { target: { value: wide.value } });
    await click();
    expect(writes.at(-1)).toEqual({
      enabled: true,
      deviceId: null,
      allowHostWide: true,
      sessionId: "",
    });
    fireEvent.change(approval, { target: { value: phone.id } });
    await act(async () => {
      fireEvent.click(
        panel.getByRole("button", { name: i18n.t("antigravityRemote.approval.enable") })
      );
    });
    expect(approvalWrites).toEqual([{ action: "enable", deviceId: phone.id, revision: null }]);
  }
);

it("q1 a reserved name with missing pairing time cannot be selected, but previous grants can be revoked", async () => {
  const all = i18n.t("antigravityRemote.takeover.devAllDevices", { lng: "en" });
  const { send, toggle, click, writes } = await open([{ ...phone, name: all, firstPairedAt: 0 }], {
    active: phone.id,
  });
  expect(toggle).toBeEnabled();
  await click();
  expect(writes).toEqual([{ enabled: false, deviceId: null, allowHostWide: false, sessionId: "" }]);
  expect(send.options[1]).toBeDisabled();
  expect(toggle).toBeDisabled();
  const panel = within(screen.getByTestId("agy-approval"));
  fireEvent.click(panel.getByRole("button", { name: "Set up approvals" }));
  expect(within(panel.getByRole("combobox")).getAllByRole("option")[1]).toBeDisabled();
});

it("q1 a previously invalid phone remains unavailable in the approval selector", async () => {
  const { approvalWrites } = await open([phone, tablet], { active: phone.id, invalid: true });
  const panel = within(screen.getByTestId("agy-approval"));
  fireEvent.click(panel.getByRole("button", { name: "Set up approvals" }));
  const select = panel.getByRole("combobox");
  expect(within(select).getByRole("option", { name: "Phone" })).toBeDisabled();
  expect(within(select).getByRole("option", { name: "Tablet" })).toBeEnabled();
  fireEvent.change(select, { target: { value: phone.id } });
  expect(panel.getByRole("button", { name: "Choose test file and enable" })).toBeDisabled();
  expect(approvalWrites).toEqual([]);
});

it("q1 a pending expired phone cannot confirm but can revoke approval", async () => {
  const { approvalWrites } = await open([phone], {
    active: phone.id,
    invalid: true,
    pending: true,
  });
  const panel = within(screen.getByTestId("agy-approval"));
  expect(panel.getByRole("button", { name: "I checked the test environment" })).toBeDisabled();
  await act(async () => {
    fireEvent.click(panel.getByRole("button", { name: "Revoke and remove" }));
  });
  expect(approvalWrites).toEqual([{ action: "clear", deviceId: null, revision: "active" }]);
});
