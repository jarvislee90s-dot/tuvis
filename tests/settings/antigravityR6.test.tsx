import { act, fireEvent, render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import "@/i18n";
import { invoke } from "@tauri-apps/api/core";
import { AntigravityRemoteSettingsCard } from "@/components/settings/AntigravityRemoteSettingsCard";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

it("agy_r6_t02_02_partial_loading", async () => {
  vi.useFakeTimers();
  try {
    let finishSetup!: (value: unknown) => void;
    let finishLink!: (value: unknown) => void;
    let setupReads = 0;
    let linkReads = 0;
    let reads = 0;
    const url = "https://antigravity.google.com/r/shadow";
    const saved = [{ pid: 17, generation: 1, live: false, officialUrl: url }];
    vi.mocked(invoke).mockImplementation(async (cmd) => {
      reads++;
      if (cmd === "read_antigravity_cli_setup") {
        if (++setupReads === 1)
          return new Promise((resolve) => {
            finishSetup = resolve;
          });
        return { statusline: "managed", takeoverEnabled: false };
      }
      if (cmd === "read_antigravity_dev_test") return { buildAllowed: true, enabled: false };
      if (cmd === "remote_devices") return [{ id: "a", name: "Shadow phone" }];
      if (cmd === "list_antigravity_instances") {
        if (++linkReads === 1)
          return new Promise((resolve) => {
            finishLink = resolve;
          });
        return saved;
      }
      throw Error("unexpected RPC");
    });
    render(<AntigravityRemoteSettingsCard />);
    const header = screen.getByTestId("tool-config-header-antigravity");
    const toggle = async () =>
      act(async () => {
        fireEvent.click(header);
      });
    const focus = async () =>
      act(async () => {
        fireEvent.focus(window);
      });
    await toggle();
    expect(screen.getByRole("option", { name: "Shadow phone" })).toBeInTheDocument();
    expect(screen.queryByText("No official link saved.")).toBeNull();
    for (let i = 0; i < 20; i++) {
      await toggle();
      const before = reads;
      await focus();
      expect(reads).toBe(before);
      await toggle();
      await focus();
    }
    expect(setupReads).toBe(1);
    expect(linkReads).toBe(1);
    await act(async () => {
      finishLink(saved);
    });
    expect(screen.getByText(url)).toBeInTheDocument();
    await act(async () => {
      vi.advanceTimersByTime(10001);
    });
    expect(screen.getByTestId("agy-takeover-state")).toHaveTextContent(/timed out/i);
    expect(setupReads).toBe(1);
    await act(async () => {
      finishSetup({ statusline: "managed", takeoverEnabled: true });
    });
    expect(screen.getByTestId("agy-takeover-state")).toHaveTextContent("Off");
    expect(setupReads).toBe(2);
    await toggle();
    expect(header.getAttribute("aria-expanded")).toBe("false");
    const before = reads;
    await act(async () => {
      vi.advanceTimersByTime(30000);
    });
    expect(reads).toBe(before);
  } finally {
    vi.useRealTimers();
  }
});

it("agy_r6_t02_global_status_and_roster_are_independent", async () => {
  const { RemoteSection } = await import("@/components/settings/RemoteSection");
  vi.useFakeTimers();
  let finishDevices!: (rows: unknown[]) => void;
  let statuses = 0;
  let roster = 0;
  vi.mocked(invoke).mockImplementation(async (cmd) => {
    if (cmd === "remote_status") {
      statuses++;
      return new Promise(() => {});
    }
    if (cmd === "remote_devices") {
      if (++roster === 1)
        return new Promise((resolve) => {
          finishDevices = resolve;
        });
      return [{ id: "b", name: "New phone", online: false, firstPairedAt: 1, lastSeenAt: 2 }];
    }
    return null;
  });
  try {
    render(<RemoteSection />);
    expect(screen.queryByText("No paired devices")).toBeNull();
    await act(async () => {
      vi.advanceTimersByTime(12_000);
    });
    expect(statuses).toBe(1);
    expect(roster).toBe(1);
    await act(async () => {
      finishDevices([]);
    });
    expect(screen.getByText("New phone")).toBeInTheDocument();
    expect(screen.queryByText("No paired devices")).toBeNull();
    expect(screen.getByText(/timed out/i)).toBeInTheDocument();
  } finally {
    vi.useRealTimers();
  }
});

it.each(["remote", "takeover"])("agy_r6_t02_write_while_polling_%s", async (scope) => {
  const { RemoteSection } = await import("@/components/settings/RemoteSection");
  vi.useFakeTimers();
  try {
    let reads = 0;
    let writes = 0;
    let releaseOld!: () => void;
    let releaseNew!: () => void;
    const remote = scope === "remote";
    const read = remote ? "remote_status" : "read_antigravity_cli_setup";
    const write = remote ? "remote_toggle" : "configure_antigravity_cli";
    const status = (old: boolean) =>
      remote
        ? { enabled: old, channels: {} }
        : {
            statusline: "managed",
            takeoverEnabled: !old,
            listener: "present",
          };
    vi.mocked(invoke).mockImplementation(async (cmd) => {
      if (cmd === read) {
        if (++reads === 1) return status(true);
        if (reads === 2)
          return new Promise((resolve) => {
            releaseOld = () => resolve(status(true));
          });
        if (reads === 3)
          return new Promise((resolve) => {
            releaseNew = () => resolve(status(false));
          });
        return status(false);
      }
      if (cmd === write) {
        writes++;
        return {
          statuslineOutcome: "managed",
          listener: "present",
          hookOutcome: "installed",
          sharedOutcome: "managed",
        };
      }
      if (cmd === "remote_devices" || cmd === "list_antigravity_instances") return [];
      if (cmd === "read_antigravity_dev_test") return { buildAllowed: true, enabled: false };
      return null;
    });
    render(remote ? <RemoteSection /> : <AntigravityRemoteSettingsCard />);
    await act(async () => {
      if (!remote) fireEvent.click(screen.getByTestId("tool-config-header-antigravity"));
    });
    const master = screen.getByRole("switch", {
      name: remote ? /enable remote access/i : /original window takeover/i,
    });
    await act(async () => {
      if (remote) vi.advanceTimersByTime(3001);
      else fireEvent.focus(window);
    });
    expect(reads).toBe(2);
    await act(async () => {
      fireEvent.click(master);
    });
    expect(writes).toBe(1);
    expect.soft(master).toBeDisabled();
    expect.soft(reads).toBe(3);
    await act(async () => {
      vi.advanceTimersByTime(30000);
    });
    expect.soft(screen.queryAllByText(/timed out/i)).not.toHaveLength(0);
    await act(async () => {
      fireEvent.click(master);
    });
    expect(writes).toBe(1);
    await act(async () => {
      releaseNew();
    });
    expect(master).toBeEnabled();
    if (remote) expect(master).not.toBeChecked();
    else expect(master).toBeChecked();
    await act(async () => {
      releaseOld();
    });
    if (remote) expect(master).not.toBeChecked();
    else expect(master).toBeChecked();
    expect(writes).toBe(1);
  } finally {
    vi.useRealTimers();
  }
});

it.each([true, false])("agy_r6_t02_status_stale_%s", async (first) => {
  const { RemoteSection } = await import("@/components/settings/RemoteSection");
  vi.useFakeTimers();
  try {
    let reads = 0;
    let writes = 0;
    vi.mocked(invoke).mockImplementation(async (cmd) => {
      if (cmd === "remote_status") {
        if (++reads === 1 && !first) return { enabled: true, channels: {} };
        return new Promise(() => {});
      }
      if (cmd === "remote_toggle") writes++;
      if (cmd === "remote_devices") return [];
      return null;
    });
    render(<RemoteSection />);
    await act(async () => {
      vi.advanceTimersByTime(0);
    });
    const master = screen.getByRole("switch", { name: /enable remote access/i });
    if (first) expect(screen.getByText(/loading/i)).toBeInTheDocument();
    await act(async () => {
      vi.advanceTimersByTime(30000);
    });
    expect(master).toBeDisabled();
    expect(screen.getByText(/timed out/i)).toBeInTheDocument();
    fireEvent.click(master);
    expect(writes).toBe(0);
    expect(reads).toBe(first ? 1 : 2);
  } finally {
    vi.useRealTimers();
  }
});

it("agy_r6_t02_link_save_drops_old_empty_read_across_collapse", async () => {
  vi.useFakeTimers();
  let releaseOld!: () => void;
  let releaseNew!: () => void;
  let releaseWrite!: () => void;
  let writes = 0;
  let reads = 0;
  const url = "https://antigravity.google.com/r/shadow";
  vi.mocked(invoke).mockImplementation(async (cmd) => {
    if (cmd === "list_antigravity_instances") {
      if (++reads === 1) return [];
      if (reads === 2)
        return new Promise((resolve) => {
          releaseOld = () => resolve([]);
        });
      return new Promise((resolve) => {
        releaseNew = () => resolve([{ pid: 0, generation: 0, live: false, officialUrl: url }]);
      });
    }
    if (cmd === "change_antigravity_target") {
      writes++;
      return new Promise((resolve) => {
        releaseWrite = () => resolve(null);
      });
    }
    if (cmd === "read_antigravity_cli_setup")
      return { statusline: "managed", takeoverEnabled: false };
    if (cmd === "read_antigravity_dev_test") return { buildAllowed: true, enabled: false };
    if (cmd === "remote_devices") return [];
    return null;
  });
  try {
    render(<AntigravityRemoteSettingsCard />);
    const header = screen.getByTestId("tool-config-header-antigravity");
    const click = async (target: HTMLElement) =>
      act(async () => {
        fireEvent.click(target);
      });
    await click(header);
    fireEvent.change(screen.getByLabelText("Official instance link"), { target: { value: url } });
    await act(async () => {
      fireEvent.focus(window);
    });
    await click(screen.getByText("Save link"));
    await click(header);
    await click(header);
    await act(async () => {
      fireEvent.focus(window);
      vi.advanceTimersByTime(10_001);
    });
    expect(reads).toBe(2);
    expect(screen.getByLabelText("Official instance link")).toBeDisabled();
    await act(async () => {
      releaseWrite();
    });
    expect.soft(reads).toBe(3);
    await act(async () => {
      releaseOld();
    });
    expect(screen.queryByText("No official link saved.")).toBeNull();
    expect(screen.getByLabelText("Official instance link")).toBeDisabled();
    await act(async () => {
      releaseNew();
    });
    expect(screen.getByText(url)).toBeInTheDocument();
    expect(writes).toBe(1);
  } finally {
    vi.useRealTimers();
  }
});

it("agy_r6_t02_explicit_retry_can_replace_a_timed_out_read", async () => {
  vi.useFakeTimers();
  try {
    let reads = 0;
    let releaseOld!: () => void;
    let releaseNew!: () => void;
    vi.mocked(invoke).mockImplementation(async (cmd) => {
      if (cmd === "read_antigravity_cli_setup") {
        if (++reads === 1)
          return new Promise((resolve) => {
            releaseOld = () =>
              resolve({ statusline: "managed", listener: "present", takeoverEnabled: false });
          });
        return new Promise((resolve) => {
          releaseNew = () =>
            resolve({ statusline: "managed", listener: "present", takeoverEnabled: true });
        });
      }
      if (cmd === "remote_devices" || cmd === "list_antigravity_instances") return [];
      if (cmd === "read_antigravity_dev_test") return { buildAllowed: true, enabled: false };
      return null;
    });
    render(<AntigravityRemoteSettingsCard />);
    await act(async () => {
      fireEvent.click(screen.getByTestId("tool-config-header-antigravity"));
    });
    await act(async () => {
      vi.advanceTimersByTime(30_000);
      fireEvent.focus(window);
    });
    expect(reads).toBe(1);
    expect(screen.getByTestId("agy-takeover-state")).toHaveTextContent(/timed out/i);
    await act(async () => {
      fireEvent.click(screen.getByText("Recheck"));
    });
    expect(reads).toBe(2);
    expect(screen.queryByText("Recheck")).toBeNull();
    await act(async () => {
      releaseNew();
    });
    expect(screen.getByRole("switch", { name: /original window takeover/i })).toBeChecked();
    await act(async () => {
      releaseOld();
    });
    expect(screen.getByRole("switch", { name: /original window takeover/i })).toBeChecked();
    expect(reads).toBe(2);
  } finally {
    vi.useRealTimers();
  }
});

it("agy_r6_t02_busy_probe_after_write_can_be_rechecked", async () => {
  vi.useFakeTimers();
  try {
    let reads = 0;
    let writes = 0;
    let releaseOld!: () => void;
    const old = { statusline: "managed", takeoverEnabled: false, listener: "present" };
    vi.mocked(invoke).mockImplementation(async (cmd) => {
      if (cmd === "read_antigravity_cli_setup") {
        reads++;
        if (reads === 1) return old;
        if (reads === 2)
          return new Promise((resolve) => {
            releaseOld = () => resolve(old);
          });
        if (reads <= 4) throw "probe_busy";
        if (reads === 5) throw "probe_timeout";
        return { ...old, takeoverEnabled: true };
      }
      if (cmd === "configure_antigravity_cli") {
        writes++;
        return {
          statuslineOutcome: "managed",
          listener: "present",
          hookOutcome: "installed",
          sharedOutcome: "managed",
        };
      }
      if (cmd === "remote_devices" || cmd === "list_antigravity_instances") return [];
      if (cmd === "read_antigravity_dev_test") return { buildAllowed: true, enabled: false };
      return null;
    });
    render(<AntigravityRemoteSettingsCard />);
    const click = async (el: HTMLElement) =>
      act(async () => {
        fireEvent.click(el);
      });
    await click(screen.getByTestId("tool-config-header-antigravity"));
    const toggle = screen.getByRole("switch", { name: /original window takeover/i });
    await act(async () => {
      fireEvent.focus(window);
    });
    await click(toggle);
    const state = screen.getByTestId("agy-takeover-state");
    expect(state).toHaveTextContent(/already running/i);
    expect(toggle).toBeDisabled();
    await click(screen.getByText("Recheck"));
    expect(state).toHaveTextContent(/already running/i);
    await click(screen.getByText("Recheck"));
    expect(state).toHaveTextContent(/timed out/i);
    await act(async () => {
      releaseOld();
    });
    expect(toggle).toBeDisabled();
    await click(screen.getByText("Recheck"));
    expect(toggle).toBeEnabled();
    expect(toggle).toBeChecked();
    expect(writes).toBe(1);
    expect(reads).toBe(6);
  } finally {
    vi.useRealTimers();
  }
});

it("agy_r6_t05_recovery_only_shows_verified_help_and_rechecks", async () => {
  let attempts = 0;
  vi.mocked(invoke).mockImplementation(async (cmd) => {
    if (cmd === "read_antigravity_cli_setup") {
      attempts++;
      return {
        statusline: "managed",
        takeoverEnabled: true,
        recoveryPrompt: attempts === 3 ? undefined : "contract_unknown",
        officialHelpVerified: attempts === 2,
        activeTurns: attempts === 2 ? 2 : undefined,
      };
    }
    if (cmd === "read_antigravity_dev_test") return { buildAllowed: true, enabled: false };
    if (cmd === "remote_devices" || cmd === "list_antigravity_instances") return [];
    throw Error("unexpected write");
  });
  render(<AntigravityRemoteSettingsCard />);
  const click = async (id: string) =>
    act(async () => {
      fireEvent.click(screen.getByTestId(id));
    });
  await click("tool-config-header-antigravity");
  const box = () => screen.getByTestId("agy-service-recovery");
  expect(box()).toHaveTextContent(/not been verified/i);
  expect(box()).not.toHaveTextContent(/agy server/);
  await click("agy-service-recheck");
  expect(box()).toHaveTextContent(/active turn/i);
  expect(box()).toHaveTextContent("agy server status");
  expect(box()).toHaveTextContent("agy server restart --help");
  await click("agy-service-recheck");
  expect(screen.queryByTestId("agy-service-recovery")).toBeNull();
  expect(attempts).toBe(3);
});
