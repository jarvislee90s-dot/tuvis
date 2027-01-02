import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

const { invoke, listen, remoteStatus, setRemoteEnabled, repairRemote, uninstallRemote } =
  vi.hoisted(() => ({
    invoke: vi.fn(),
    listen: vi.fn(),
    remoteStatus: vi.fn(),
    setRemoteEnabled: vi.fn(),
    repairRemote: vi.fn(),
    uninstallRemote: vi.fn(),
  }));
vi.mock("@/lib/api/remote", async (original) => ({
  ...(await original<typeof import("@/lib/api/remote")>()),
  getOpenCodeRemoteStatus: remoteStatus,
  setOpenCodeRemoteEnabled: setRemoteEnabled,
  repairOpenCodeRemotePlugins: repairRemote,
  uninstallOpenCodeRemotePlugins: uninstallRemote,
}));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));
vi.mock("@tauri-apps/api/event", () => ({ listen }));
import i18n from "@/i18n";
import { OpenCodeNativeSection } from "@/components/settings/OpenCodeNativeSection";

const t = (key: string) => i18n.t(`settings.openCodeNative.${key}`);
type Policy = "native_only" | "legacy_compatible";
let policy: Policy;
let configurable: boolean;
const bridge = (integrity = "missing", connected = false) => ({
  nativePlatformSupported: true,
  bridgeManagementSupported: true,
  install: {
    pluginPath: "/plugin",
    configPath: "/config",
    pluginInstalled: integrity !== "missing",
    configRegistered: integrity !== "missing",
    integrity,
    backupPath: null,
  },
  bridge: connected ? { attested: true, peerPid: 4242 } : null,
  reloadTriggered: false,
  reloadError: null,
});
const view = (
  enabled = false,
  observer: unknown = "absent",
  integrity = "missing",
  connected = false,
  issues: string[] = []
) => ({ enabled, observer, bridge: bridge(integrity, connected), issues });
const roots = (loadState?: string, loadedRoots: string[] = []) => ({
  status: "current",
  installRoot: "C:/install",
  loadedRoots,
  ...(loadState ? { loadState } : {}),
});

beforeEach(() => {
  policy = "native_only";
  configurable = false;
  for (const mock of [
    invoke,
    listen,
    remoteStatus,
    setRemoteEnabled,
    repairRemote,
    uninstallRemote,
  ])
    mock.mockReset();
  listen.mockResolvedValue(() => {});
  invoke.mockImplementation(async (command, args) => {
    if (command === "opencode_interaction_policy_status")
      return { policy, legacyConfigurable: configurable };
    if (command === "opencode_interaction_policy_set") {
      policy = args.policy;
      return;
    }
  });
  remoteStatus.mockResolvedValue(view());
  setRemoteEnabled.mockImplementation(async (enabled: boolean) =>
    enabled ? view(true, "current", "current") : view(false, "current", "current")
  );
  repairRemote.mockResolvedValue(view(true, "current", "current"));
  uninstallRemote.mockResolvedValue(view(true));
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});
async function state(expected: string) {
  await waitFor(() =>
    expect(screen.getByTestId("opencode-native-status")).toHaveAttribute("data-state", expected)
  );
}
async function details() {
  fireEvent.click(screen.getByTestId("opencode-native-details-toggle"));
  return screen.findByTestId("opencode-native-details");
}
async function advanced() {
  const panel = await details();
  fireEvent.click(within(panel).getByTestId("opencode-remote-advanced"));
  return panel;
}
async function toggle(panel: HTMLElement) {
  const control = within(panel).getByTestId("opencode-remote-toggle");
  await waitFor(() => expect(control).toBeEnabled());
  return control;
}

it("enables remote control when plugins are missing", async () => {
  render(<OpenCodeNativeSection />);
  await state("off");
  const control = await toggle(await details());
  fireEvent.click(control);
  await waitFor(() => expect(setRemoteEnabled).toHaveBeenCalledWith(true));
  await state("pending");
});
it("disabling remote control preserves installed plugins", async () => {
  remoteStatus.mockResolvedValue(view(true, "current", "current"));
  render(<OpenCodeNativeSection />);
  await state("pending");
  const control = await toggle(await details());
  fireEvent.click(control);
  await waitFor(() => expect(setRemoteEnabled).toHaveBeenCalledWith(false));
  await state("off");
  expect(uninstallRemote).not.toHaveBeenCalled();
});
it.each(["partial", "outdated"])(
  "repairs %s bridge files without changing preference",
  async (integrity) => {
    remoteStatus.mockResolvedValue(view(true, "current", integrity));
    render(<OpenCodeNativeSection />);
    await state(integrity);
    const panel = await details();
    fireEvent.click(within(panel).getByTestId("opencode-remote-repair"));
    await waitFor(() => expect(repairRemote).toHaveBeenCalledOnce());
    expect(setRemoteEnabled).not.toHaveBeenCalled();
    expect(await toggle(panel)).toHaveAttribute("aria-checked", "true");
  }
);
it("manual uninstall does not change remote preference", async () => {
  remoteStatus.mockResolvedValue(view(true, "current", "current"));
  render(<OpenCodeNativeSection />);
  await state("pending");
  const panel = await details();
  fireEvent.click(within(panel).getByTestId("opencode-remote-uninstall"));
  await waitFor(() => expect(uninstallRemote).toHaveBeenCalledOnce());
  await state("partial");
  expect(await toggle(panel)).toHaveAttribute("aria-checked", "true");
  expect(setRemoteEnabled).not.toHaveBeenCalled();
});
it("enabling uses the unified aggregate operation once", async () => {
  render(<OpenCodeNativeSection />);
  await state("off");
  fireEvent.click(await toggle(await details()));
  await waitFor(() => expect(setRemoteEnabled).toHaveBeenCalledOnce());
  expect(repairRemote).not.toHaveBeenCalled();
});
it("disabled preference remains off even with both plugins installed", async () => {
  remoteStatus.mockResolvedValue(view(false, "current", "current", true));
  render(<OpenCodeNativeSection />);
  await state("off");
  expect(await toggle(await details())).toHaveAttribute("aria-checked", "false");
});
it("partial installation is reported while preference remains enabled", async () => {
  remoteStatus.mockResolvedValue(view(true, "current", "missing"));
  render(<OpenCodeNativeSection />);
  await state("partial");
  expect(await toggle(await details())).toHaveAttribute("aria-checked", "true");
});
it("successful repair clears aggregate health issues", async () => {
  remoteStatus.mockResolvedValue(view(true, "current", "missing", false, ["bridge locked"]));
  render(<OpenCodeNativeSection />);
  await state("failed");
  fireEvent.click(within(await details()).getByTestId("opencode-remote-repair"));
  await state("pending");
  expect(screen.getByTestId("opencode-native-status")).not.toHaveTextContent("bridge locked");
});
it("Windows supports unified plugin management", async () => {
  configurable = true;
  render(<OpenCodeNativeSection />);
  await state("off");
  fireEvent.click(await toggle(await details()));
  await waitFor(() => expect(setRemoteEnabled).toHaveBeenCalledWith(true));
  await state("pending");
});
it("unsupported bridge capability is explained in advanced details", async () => {
  remoteStatus.mockResolvedValue({
    ...view(true, "current"),
    bridge: { ...bridge(), nativePlatformSupported: false, bridgeManagementSupported: false },
  });
  render(<OpenCodeNativeSection />);
  await state("pending");
  expect(within(await advanced()).getByTestId("opencode-bridge-status")).toHaveTextContent(
    t("bridge.unsupported")
  );
});
it("Windows disabling uses preference operation rather than uninstall", async () => {
  configurable = true;
  remoteStatus.mockResolvedValue(view(true, "current", "current"));
  render(<OpenCodeNativeSection />);
  await state("pending");
  fireEvent.click(await toggle(await details()));
  await waitFor(() => expect(setRemoteEnabled).toHaveBeenCalledWith(false));
  expect(uninstallRemote).not.toHaveBeenCalled();
});
it("Windows repair uses the unified repair operation", async () => {
  configurable = true;
  remoteStatus.mockResolvedValue(view(true, "outdated", "current"));
  render(<OpenCodeNativeSection />);
  await state("outdated");
  fireEvent.click(within(await details()).getByTestId("opencode-remote-repair"));
  await waitFor(() => expect(repairRemote).toHaveBeenCalledOnce());
});
it("Windows bridge management does not claim readiness before connection", async () => {
  configurable = true;
  remoteStatus.mockResolvedValue(view(true, "current", "current"));
  render(<OpenCodeNativeSection />);
  await state("pending");
  expect(screen.getByTestId("opencode-native-status")).not.toHaveTextContent(t("statusReady"));
});
it("Windows uninstall is an explicit operation independent of preference", async () => {
  configurable = true;
  remoteStatus.mockResolvedValue(view(true, "current", "current"));
  render(<OpenCodeNativeSection />);
  await state("pending");
  fireEvent.click(within(await details()).getByTestId("opencode-remote-uninstall"));
  await waitFor(() => expect(uninstallRemote).toHaveBeenCalledOnce());
  expect(setRemoteEnabled).not.toHaveBeenCalled();
});
it("shows install root separately from observed loaded roots", async () => {
  remoteStatus.mockResolvedValue(view(true, roots("mismatch", ["D:/loaded"]), "current"));
  render(<OpenCodeNativeSection />);
  await state("pending");
  const panel = await advanced();
  expect(within(panel).getByTestId("opencode-observer-install-root")).toHaveTextContent(
    "C:/install"
  );
  expect(within(panel).getByTestId("opencode-observer-loaded-roots")).toHaveTextContent(
    "D:/loaded"
  );
});
it("does not infer a loaded root from installed files", async () => {
  remoteStatus.mockResolvedValue(view(true, roots("unobserved"), "current"));
  render(<OpenCodeNativeSection />);
  await state("pending");
  expect(within(await advanced()).getByTestId("opencode-observer-loaded-roots")).toHaveAttribute(
    "data-observed",
    "false"
  );
});
it("remote preference never touches the retired interaction policy commands", async () => {
  configurable = true;
  policy = "legacy_compatible";
  render(<OpenCodeNativeSection />);
  await state("off");
  fireEvent.click(await toggle(await details()));
  await waitFor(() => expect(setRemoteEnabled).toHaveBeenCalledWith(true));
  expect(invoke).not.toHaveBeenCalledWith("opencode_interaction_policy_status", expect.anything());
  expect(invoke).not.toHaveBeenCalledWith("opencode_interaction_policy_set", expect.anything());
});
it("never renders a legacy interaction toggle, even when the old policy status reports it configurable", async () => {
  configurable = true;
  policy = "legacy_compatible";
  render(<OpenCodeNativeSection />);
  await state("off");
  const panel = await advanced();
  expect(within(panel).queryByTestId("opencode-legacy-switch")).toBeNull();
  expect(within(panel).queryByTestId("opencode-policy-retry")).toBeNull();
  expect(within(panel).queryByRole("alert")).toBeNull();
  expect(invoke).not.toHaveBeenCalledWith("opencode_interaction_policy_status", expect.anything());
  expect(invoke).not.toHaveBeenCalledWith("opencode_interaction_policy_set", expect.anything());
});
it("no legacy opt-in exists, so enabling remote control never mutates plugins", async () => {
  configurable = true;
  policy = "legacy_compatible";
  render(<OpenCodeNativeSection />);
  await state("off");
  const panel = await advanced();
  expect(within(panel).queryByTestId("opencode-legacy-switch")).toBeNull();
  fireEvent.click(within(panel).getByTestId("opencode-remote-toggle"));
  await waitFor(() => expect(setRemoteEnabled).toHaveBeenCalledWith(true));
  expect(repairRemote).not.toHaveBeenCalled();
  expect(uninstallRemote).not.toHaveBeenCalled();
});
it("ready status is visible while details are initially collapsed", async () => {
  remoteStatus.mockResolvedValue(view(true, "current", "current", true));
  render(<OpenCodeNativeSection />);
  await state("ready");
  expect(screen.getByTestId("opencode-native-status")).toHaveTextContent(t("statusReady"));
  expect(screen.queryByTestId("opencode-native-details")).toBeNull();
});
it("header controls the first disclosure without nested interactive controls", async () => {
  render(<OpenCodeNativeSection />);
  await state("off");
  const header = screen.getByTestId("opencode-native-details-toggle");
  expect(header).toHaveAttribute("aria-expanded", "false");
  expect(header.querySelectorAll("button, input, a, [role='switch']")).toHaveLength(0);
  fireEvent.click(header);
  expect(header).toHaveAttribute("aria-expanded", "true");
  fireEvent.click(header);
  expect(screen.queryByTestId("opencode-native-details")).toBeNull();
});
it("advanced disclosure keeps plugin details hidden until opened", async () => {
  render(<OpenCodeNativeSection />);
  await state("off");
  const panel = await details();
  const button = within(panel).getByTestId("opencode-remote-advanced");
  expect(within(panel).queryByTestId("opencode-observer")).toBeNull();
  fireEvent.click(button);
  expect(button).toHaveAttribute("aria-expanded", "true");
  expect(within(panel).getByTestId("opencode-observer")).toBeInTheDocument();
});
it.each(["opencode-remote-repair", "opencode-remote-uninstall"])(
  "conflict offers explicit recovery action %s",
  async (id) => {
    remoteStatus.mockResolvedValue(view(true, "conflict", "current"));
    render(<OpenCodeNativeSection />);
    await state("conflict");
    const panel = await details();
    fireEvent.click(within(panel).getByTestId(id));
    await waitFor(() =>
      expect(id.endsWith("repair") ? repairRemote : uninstallRemote).toHaveBeenCalledOnce()
    );
  }
);
it("never renders the legacy switch when configuration is unavailable", async () => {
  render(<OpenCodeNativeSection />);
  await state("off");
  expect(within(await advanced()).queryByTestId("opencode-legacy-switch")).toBeNull();
});
it("a remount still shows no legacy toggle and never reads the policy", async () => {
  configurable = true;
  policy = "legacy_compatible";
  const first = render(<OpenCodeNativeSection />);
  await state("off");
  expect(within(await advanced()).queryByTestId("opencode-legacy-switch")).toBeNull();
  expect(invoke).not.toHaveBeenCalledWith("opencode_interaction_policy_status", expect.anything());
  first.unmount();
  render(<OpenCodeNativeSection />);
  const reopened = await advanced();
  expect(within(reopened).queryByTestId("opencode-legacy-switch")).toBeNull();
  expect(invoke).not.toHaveBeenCalledWith("opencode_interaction_policy_status", expect.anything());
});
it("remote control keeps working when the retired policy command would fail", async () => {
  configurable = true;
  invoke.mockImplementation(async (command) => {
    if (command.startsWith("opencode_interaction_policy")) throw Error("retired");
  });
  render(<OpenCodeNativeSection />);
  await state("off");
  fireEvent.click(await toggle(await details()));
  await waitFor(() => expect(setRemoteEnabled).toHaveBeenCalledWith(true));
  await state("pending");
  expect(screen.queryByTestId("opencode-policy-retry")).toBeNull();
  expect(screen.queryByRole("alert")).toBeNull();
});
it("status refresh is read-only and never calls the retired policy commands", async () => {
  configurable = true;
  policy = "legacy_compatible";
  render(<OpenCodeNativeSection />);
  await state("off");
  const panel = await advanced();
  fireEvent.click(within(panel).getByTestId("opencode-native-recheck"));
  await waitFor(() => expect(remoteStatus.mock.calls.length).toBeGreaterThan(1));
  expect(invoke).not.toHaveBeenCalledWith("opencode_interaction_policy_status", expect.anything());
  expect(invoke).not.toHaveBeenCalledWith("opencode_interaction_policy_set", expect.anything());
});
it("a policy-changed notification cannot resurrect the legacy toggle", async () => {
  configurable = true;
  policy = "legacy_compatible";
  render(<OpenCodeNativeSection />);
  await state("off");
  const panel = await advanced();
  expect(within(panel).queryByTestId("opencode-legacy-switch")).toBeNull();

  // 旧事件若仍从后端漏出，设置页忽略它：不读策略、不渲染开关、不弹错误
  const listener = listen.mock.calls.find(
    ([event]) => event === "opencode-interaction-policy-changed"
  );
  expect(listener).toBeUndefined();
  policy = "native_only";
  act(() => {
    for (const [event, handler] of listen.mock.calls) {
      if (event === "opencode-interaction-policy-changed") handler();
    }
  });
  expect(within(panel).queryByTestId("opencode-legacy-switch")).toBeNull();
  expect(screen.queryByRole("alert")).toBeNull();
  expect(invoke).not.toHaveBeenCalledWith("opencode_interaction_policy_status", expect.anything());
});
it("shows observer and missing bridge independently", async () => {
  remoteStatus.mockResolvedValue(view(true, "current", "missing"));
  render(<OpenCodeNativeSection />);
  await state("partial");
  const panel = await advanced();
  expect(within(panel).getByTestId("opencode-observer-status")).toHaveTextContent(
    t("observer.current")
  );
  expect(within(panel).getByTestId("opencode-bridge-status")).toHaveTextContent(
    t("bridge.notInstalled")
  );
});
it("recheck reads aggregate status without mutations", async () => {
  remoteStatus.mockResolvedValue(view(true, "current", "current"));
  render(<OpenCodeNativeSection />);
  await state("pending");
  const panel = await advanced();
  const count = remoteStatus.mock.calls.length;
  fireEvent.click(within(panel).getByTestId("opencode-native-recheck"));
  await waitFor(() => expect(remoteStatus).toHaveBeenCalledTimes(count + 1));
  expect(setRemoteEnabled).not.toHaveBeenCalled();
  expect(repairRemote).not.toHaveBeenCalled();
  expect(uninstallRemote).not.toHaveBeenCalled();
});
it("repair updates mismatch to matched evidence", async () => {
  remoteStatus.mockResolvedValue(
    view(true, { ...roots("mismatch", ["D:/loaded"]), status: "outdated" }, "current")
  );
  repairRemote.mockResolvedValue(view(true, roots("matched", ["C:/install"]), "current"));
  render(<OpenCodeNativeSection />);
  await state("outdated");
  const panel = await advanced();
  expect(within(panel).getByTestId("opencode-observer-restart")).toBeInTheDocument();
  fireEvent.click(within(panel).getByTestId("opencode-remote-repair"));
  await waitFor(() => expect(within(panel).queryByTestId("opencode-observer-restart")).toBeNull());
  expect(within(panel).getByTestId("opencode-observer-loaded-roots")).toHaveTextContent(
    "C:/install"
  );
});
it("legacy root payload without load state shows no inferred hint", async () => {
  remoteStatus.mockResolvedValue(view(true, roots(undefined, ["D:/loaded"]), "current"));
  render(<OpenCodeNativeSection />);
  await state("pending");
  const panel = await advanced();
  expect(within(panel).queryByTestId("opencode-observer-awaiting-load")).toBeNull();
  expect(within(panel).queryByTestId("opencode-observer-restart")).toBeNull();
});
it.each(["current", "outdated"])("unobserved %s observer shows awaiting hint", async (status) => {
  remoteStatus.mockResolvedValue(view(true, { ...roots("unobserved"), status }, "current"));
  render(<OpenCodeNativeSection />);
  await state(status === "current" ? "pending" : "outdated");
  const panel = await advanced();
  expect(within(panel).getByTestId("opencode-observer-awaiting-load")).toHaveTextContent(
    t("observer.awaitingLoad")
  );
  expect(within(panel).queryByTestId("opencode-observer-restart")).toBeNull();
});
it("matched root has no restart or awaiting hint", async () => {
  remoteStatus.mockResolvedValue(view(true, roots("matched", ["C:/install"]), "current"));
  render(<OpenCodeNativeSection />);
  await state("pending");
  const panel = await advanced();
  expect(within(panel).queryByTestId("opencode-observer-restart")).toBeNull();
  expect(within(panel).queryByTestId("opencode-observer-awaiting-load")).toBeNull();
});
it("enabling preserves matched evidence returned by aggregate operation", async () => {
  remoteStatus.mockResolvedValue(view(false, roots("matched", ["C:/install"])));
  setRemoteEnabled.mockResolvedValue(view(true, roots("matched", ["C:/install"]), "current"));
  render(<OpenCodeNativeSection />);
  await state("off");
  const panel = await details();
  fireEvent.click(await toggle(panel));
  await state("pending");
  fireEvent.click(within(panel).getByTestId("opencode-remote-advanced"));
  expect(within(panel).getByTestId("opencode-observer-loaded-roots")).toHaveAttribute(
    "data-observed",
    "true"
  );
});
it("action error remains visible after successful status refresh", async () => {
  setRemoteEnabled.mockRejectedValue(Error("observer disk full"));
  render(<OpenCodeNativeSection />);
  await state("off");
  fireEvent.click(await toggle(await details()));
  await state("failed");
  expect(screen.getByTestId("opencode-native-status")).toHaveTextContent("observer disk full");
  expect(remoteStatus).toHaveBeenCalledTimes(2);
});
it("foreign observer conflict does not claim readiness", async () => {
  setRemoteEnabled.mockResolvedValue(view(true, "conflict", "current"));
  render(<OpenCodeNativeSection />);
  await state("off");
  const panel = await details();
  fireEvent.click(await toggle(panel));
  await state("conflict");
  expect(screen.getByTestId("opencode-native-status")).not.toHaveTextContent(t("statusReady"));
});
it("foreign bridge conflict offers repair without claiming readiness", async () => {
  remoteStatus.mockResolvedValue(view(true, "current", "conflict"));
  render(<OpenCodeNativeSection />);
  await state("conflict");
  const panel = await details();
  expect(within(panel).getByTestId("opencode-remote-repair")).toBeEnabled();
  expect(screen.getByTestId("opencode-native-status")).not.toHaveTextContent(t("statusReady"));
});
it("aggregate health issue reports failure reason", async () => {
  remoteStatus.mockResolvedValue(
    view(true, "current", "current", false, ["bridge confirm timeout"])
  );
  render(<OpenCodeNativeSection />);
  await state("failed");
  expect(screen.getByTestId("opencode-native-status")).toHaveTextContent("bridge confirm timeout");
  expect(screen.getByTestId("opencode-native-status")).toHaveAttribute("role", "alert");
});
it("unknown initial plugin state disables remote switch", async () => {
  remoteStatus.mockRejectedValue(Error("offline"));
  render(<OpenCodeNativeSection />);
  await state("failed");
  const panel = await details();
  expect(within(panel).getByTestId("opencode-remote-toggle")).toBeDisabled();
  expect(screen.getByTestId("opencode-native-status")).not.toHaveTextContent(t("statusOff"));
});

it("warns when a running OpenCode service is still connected with v1 bridge plugin", async () => {
  remoteStatus.mockResolvedValue({
    enabled: true,
    observer: "current",
    bridge: {
      ...bridge("current", false),
      bridge: {
        attested: false,
        peerPid: 4242,
        livePeerCount: 1,
        v1UpgradeRequired: true,
      },
    },
    issues: [],
  });
  render(<OpenCodeNativeSection />);
  await state("outdated");
  expect(screen.getByTestId("opencode-native-status")).toHaveTextContent(
    t("bridge.v1UpgradeRequired")
  );
  const panel = await details();
  expect(within(panel).getByTestId("opencode-bridge-v1-upgrade")).toHaveTextContent(
    t("bridge.v1UpgradeRequired")
  );
  fireEvent.click(within(panel).getByTestId("opencode-remote-advanced"));
  expect(within(panel).getByTestId("opencode-bridge-peer-count")).toHaveTextContent("1");
});

it("shows live peer count when multiple v2 peers are connected", async () => {
  remoteStatus.mockResolvedValue({
    enabled: true,
    observer: "current",
    bridge: {
      ...bridge("current", false),
      bridge: {
        attested: true,
        peerPid: null,
        livePeerCount: 2,
        v1UpgradeRequired: false,
      },
    },
    issues: [],
  });
  render(<OpenCodeNativeSection />);
  await state("ready");
  const panel = await advanced();
  expect(within(panel).getByTestId("opencode-bridge-peer-count")).toHaveTextContent("2");
  expect(within(panel).getByTestId("opencode-bridge-status")).toHaveTextContent("2");
  expect(within(panel).getByTestId("opencode-bridge-status")).not.toHaveTextContent("PID ?");
  expect(within(panel).queryByTestId("opencode-bridge-v1-upgrade")).toBeNull();
});

it("r3_diagnostics separates installed assets, unknown load and stopped listener", async () => {
  remoteStatus.mockResolvedValue(view(true, "current", "current"));
  render(<OpenCodeNativeSection />);
  await state("pending");
  const panel = await advanced();
  expect(within(panel).getByTestId("opencode-bridge-listener")).toHaveTextContent(
    t("bridge.stopped")
  );
  expect(within(panel).getByTestId("opencode-observer-load")).toHaveTextContent(
    t("observer.unknownLoad")
  );
});

it("r3_diagnostics listening without handshake remains pending", async () => {
  remoteStatus.mockResolvedValue({
    ...view(true, roots("matched"), "current"),
    bridge: { ...bridge("current"), bridge: { attested: false, livePeerCount: 0 } },
  });
  render(<OpenCodeNativeSection />);
  await state("pending");
  const panel = await advanced();
  expect(within(panel).getByTestId("opencode-bridge-listener")).toHaveTextContent(
    t("bridge.listening")
  );
  expect(within(panel).getByTestId("opencode-bridge-status")).toHaveTextContent(
    t("bridge.noHandshake")
  );
});

it("r3_diagnostics a v2 handshake cannot replace the current consumer", async () => {
  remoteStatus.mockResolvedValue({
    ...view(true, roots("matched", ["C:/install"]), "current"),
    bridge: { ...bridge("current", true), generationReady: false },
  });
  render(<OpenCodeNativeSection />);
  await state("pending");
  expect(screen.getByTestId("opencode-native-status")).toHaveTextContent(
    t("bridge.consumerPending")
  );
  expect(within(await advanced()).getByTestId("opencode-bridge-consumer")).toHaveTextContent(
    t("bridge.consumerPending")
  );
});

it("r3_diagnostics current Mac loaded identity and same-listener consumer can reach ready", async () => {
  const root = "/fixture/config/opencode";
  const snapshot = (loadState: string) => ({
    ...view(true, { ...roots(loadState, [root]), installRoot: root }, "current"),
    bridge: { ...bridge("current", true), generationReady: true },
  });
  remoteStatus.mockResolvedValueOnce(snapshot("unobserved")).mockResolvedValue(snapshot("matched"));
  render(<OpenCodeNativeSection />);
  await state("pending");
  const panel = await advanced();
  fireEvent.click(within(panel).getByTestId("opencode-native-recheck"));
  await state("ready");
  expect(within(panel).getByTestId("opencode-observer-load")).toHaveTextContent(
    t("observer.matched")
  );
  expect(within(panel).getByTestId("opencode-bridge-consumer")).toHaveTextContent(
    t("bridge.consumerReady")
  );
  expect(setRemoteEnabled).not.toHaveBeenCalled();
  expect(repairRemote).not.toHaveBeenCalled();
  expect(uninstallRemote).not.toHaveBeenCalled();
});

it("r3_diagnostics_fix1 unset preference differs from off and a failed refresh", async () => {
  remoteStatus
    .mockResolvedValueOnce({ ...view(), preferenceSet: false })
    .mockResolvedValueOnce({ ...view(), preferenceSet: true })
    .mockRejectedValueOnce(Error("OC_PREFERENCE_READ_FAILED"));
  render(<OpenCodeNativeSection />);
  await state("off");
  expect(screen.getByTestId("opencode-native-status")).toHaveTextContent(t("statusUnset"));
  const recheck = within(await advanced()).getByTestId("opencode-native-recheck");
  fireEvent.click(recheck);
  await waitFor(() =>
    expect(screen.getByTestId("opencode-native-status")).toHaveTextContent(t("statusOff"))
  );
  fireEvent.click(recheck);
  await state("failed");
  expect(screen.getByTestId("opencode-native-status")).toHaveTextContent(t("statusReadFailed"));
  expect(setRemoteEnabled).not.toHaveBeenCalled();
  expect(repairRemote).not.toHaveBeenCalled();
});

it("远程关闭、无窗仍可在桌面核对失效设备，取消零写，确认后不重复归档", async () => {
  invoke
    .mockResolvedValueOnce({ status: "unsent", revision: "one" })
    .mockResolvedValueOnce({ status: "unknown", revision: "two" })
    .mockResolvedValueOnce({ archived: true })
    .mockResolvedValueOnce({ status: "none" });
  render(<OpenCodeNativeSection />);
  await state("off");
  const panel = await details();
  const click = async (id: string) =>
    fireEvent.click(await within(panel).findByTestId("oc-archive-" + id));
  await click("review");
  await click("cancel");
  expect(invoke.mock.calls).toEqual([["opencode_revoked_archive_review"]]);
  await click("review");
  await click("confirm");
  await screen.findByTestId("oc-archive-none");
  expect(invoke.mock.calls).toEqual([
    ["opencode_revoked_archive_review"],
    ["opencode_revoked_archive_review"],
    ["opencode_revoked_archive_confirm", { revision: "two" }],
    ["opencode_revoked_archive_review"],
  ]);
  expect(setRemoteEnabled).not.toHaveBeenCalled();
});

it("桌面 IPC 未返回时应超时回到只读核对，旧确认迟到不显示成功", async () => {
  let resolve!: (value: unknown) => void;
  invoke.mockResolvedValueOnce({ status: "unknown", revision: "old" }).mockImplementationOnce(
    () =>
      new Promise((done) => {
        resolve = done;
      })
  );
  render(<OpenCodeNativeSection />);
  await state("off");
  await details();
  fireEvent.click(screen.getByTestId("oc-archive-review"));
  const confirm = await screen.findByTestId("oc-archive-confirm");
  vi.useFakeTimers();
  try {
    fireEvent.click(confirm);
    await act(() => vi.advanceTimersByTimeAsync(16000));
    expect(screen.getByTestId("oc-archive-failed")).toBeVisible();
    await act(async () => {
      resolve({ archived: true });
      await Promise.resolve();
    });
    expect(screen.getByTestId("oc-archive-review")).toBeEnabled();
    expect(invoke).toHaveBeenCalledTimes(2);
    expect(screen.queryByTestId("oc-archive-confirm")).toBeNull();
  } finally {
    vi.useRealTimers();
  }
});
