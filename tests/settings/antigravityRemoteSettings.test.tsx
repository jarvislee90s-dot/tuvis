import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import "@/i18n";
import { invoke } from "@tauri-apps/api/core";
import { AntigravityRemoteSettingsCard } from "@/components/settings/AntigravityRemoteSettingsCard";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
it("binds only the chosen live generation, clears drafts and permits expired target removal", async () => {
  const rpc = vi.mocked(invoke);
  const old = {
    pid: 1,
    generation: 20,
    live: false,
    officialUrl: "https://antigravity.google.com/r/old",
  };
  const live = { pid: 1, generation: 30, live: true, officialUrl: null };
  rpc
    .mockResolvedValueOnce([live, old])
    .mockResolvedValueOnce({ mode: "unset", revision: "missing", owned: false, supported: false });
  render(<AntigravityRemoteSettingsCard />);
  expect(rpc).not.toHaveBeenCalled();
  fireEvent.click(screen.getByTestId("tool-config-header-antigravity"));
  const select = await screen.findByRole("combobox");
  expect(screen.queryByLabelText("Official instance link")).toBeNull();
  fireEvent.change(select, { target: { value: "1:30" } });
  const draft = "https://antigravity.google.com/r/new?p=c%2Fchat";
  fireEvent.change(screen.getByLabelText("Official instance link"), { target: { value: draft } });
  fireEvent.change(select, { target: { value: "1:20" } });
  rpc.mockResolvedValueOnce(null).mockResolvedValueOnce([live]);
  fireEvent.click(screen.getByText("Remove link"));
  expect(rpc).toHaveBeenCalledWith("change_antigravity_target", {
    pid: 1,
    generation: 20,
    url: null,
  });
  const input = await screen.findByLabelText("Official instance link");
  expect(input).toHaveValue("");
  fireEvent.change(input, { target: { value: draft } });
  rpc.mockRejectedValueOnce("stale");
  fireEvent.click(screen.getByText("Save link"));
  expect(await screen.findByRole("alert")).toHaveTextContent("instance changed");
  expect(rpc).toHaveBeenCalledWith("change_antigravity_target", {
    pid: 1,
    generation: 30,
    url: draft,
  });
  rpc
    .mockResolvedValueOnce(null)
    .mockResolvedValueOnce([{ ...live, officialUrl: "https://antigravity.google.com/r/new" }]);
  fireEvent.click(screen.getByText("Save link"));
  await waitFor(() =>
    expect(screen.getByText("https://antigravity.google.com/r/new")).toBeInTheDocument()
  );
  expect(screen.getByLabelText("Official instance link")).toHaveValue("");
});

it("saves shared CLI settings only after confirmation and restores the owned revision", async () => {
  const rpc = vi.mocked(invoke);
  rpc.mockReset();
  const original = { mode: "attach", revision: "a", owned: false, supported: true };
  rpc.mockResolvedValueOnce([]).mockResolvedValueOnce(original);
  render(<AntigravityRemoteSettingsCard />);
  fireEvent.click(screen.getByTestId("tool-config-header-antigravity"));
  const auto = await screen.findByRole("radio", { name: /Start automatically/ });
  fireEvent.click(auto);
  expect(rpc).not.toHaveBeenCalledWith("change_agy_shared", expect.anything());
  rpc.mockResolvedValueOnce({ ...original, mode: "auto-start", revision: "b", owned: true });
  fireEvent.click(screen.getByText("Save CLI setting"));
  expect(rpc).toHaveBeenCalledWith("change_agy_shared", { expected: "a", mode: "auto-start" });
  rpc.mockResolvedValueOnce(original);
  fireEvent.click(await screen.findByText("Restore previous setting"));
  expect(rpc).toHaveBeenCalledWith("change_agy_shared", { expected: "b", mode: "restore" });
  await waitFor(() => expect(screen.queryByText("Restore previous setting")).toBeNull());
  expect(vi.mocked(invoke)).not.toHaveBeenCalledWith(
    "change_antigravity_target",
    expect.anything()
  );
});

it("keeps unsupported platforms read-only even with an ownership record", async () => {
  const rpc = vi.mocked(invoke);
  rpc.mockReset();
  const view = { mode: "off", revision: "c", owned: true, supported: false };
  rpc.mockResolvedValueOnce([]).mockResolvedValueOnce(view);
  render(<AntigravityRemoteSettingsCard />);
  fireEvent.click(screen.getByTestId("tool-config-header-antigravity"));
  expect(await screen.findByRole("radio", { name: /Start automatically/ })).toBeDisabled();
  expect(screen.getByText("Save CLI setting")).toBeDisabled();
  expect(screen.queryByText("Restore previous setting")).toBeNull();
  expect(screen.getByText(/read-only on this platform/)).toBeInTheDocument();
});

it("can restore after a failed CLI check and handles a stale revision", async () => {
  const rpc = vi.mocked(invoke);
  rpc.mockReset();
  const view = { mode: "off", revision: "c", owned: true, supported: true };
  rpc.mockResolvedValueOnce([]).mockResolvedValueOnce(view);
  render(<AntigravityRemoteSettingsCard />);
  fireEvent.click(screen.getByTestId("tool-config-header-antigravity"));
  fireEvent.click(await screen.findByRole("radio", { name: /Start automatically/ }));
  rpc.mockRejectedValueOnce("unsupported");
  fireEvent.click(screen.getByText("Save CLI setting"));
  expect(await screen.findByRole("alert")).toHaveTextContent("Saving requires");
  rpc.mockRejectedValueOnce("stale");
  fireEvent.click(screen.getByText("Restore previous setting"));
  expect(await screen.findByRole("alert")).toHaveTextContent("Refresh before trying again");
  expect(screen.queryByText("Restore previous setting")).toBeNull();
  expect(rpc).toHaveBeenCalledWith("change_agy_shared", { expected: "c", mode: "restore" });
});

it("checks only the explicitly selected CLI window and clears results on selection", async () => {
  const rpc = vi.mocked(invoke);
  rpc.mockReset();
  rpc
    .mockResolvedValueOnce([
      { pid: 1, generation: 20, live: true, officialUrl: "https://antigravity.google.com/r/A" },
    ])
    .mockResolvedValueOnce({ mode: "off", supported: false });
  render(<AntigravityRemoteSettingsCard />);
  fireEvent.click(screen.getByTestId("tool-config-header-antigravity"));
  const project = "same-project".repeat(10);
  rpc.mockResolvedValueOnce([
    { sessionId: "agy:cli:10:42:x", pid: 42, project },
    { sessionId: "agy:cli:10:42:y", pid: 42, project },
  ]);
  fireEvent.click(await screen.findByText("List CLI windows"));
  const select = await screen.findByLabelText("CLI window");
  const options = screen.getAllByRole("option", { name: /same-project/ });
  expect(options).toHaveLength(2);
  expect(options[0].textContent).not.toEqual(options[1].textContent);
  expect(options[0].textContent).toContain("PID 42");
  expect(select.textContent).not.toContain("agy:cli:");
  const check = screen.getByText("Check connection");
  expect(check).toBeDisabled();
  fireEvent.change(select, { target: { value: "agy:cli:10:42:y" } });
  expect(rpc).toHaveBeenCalledTimes(3);
  rpc.mockResolvedValueOnce({ status: "shared" });
  fireEvent.click(check);
  await screen.findByText(/Connected to the local shared service/);
  expect(rpc).toHaveBeenCalledWith("diagnose_agy_cli_connection", { sessionId: "agy:cli:10:42:y" });
  expect(screen.getByText("Original window verified at the last check.")).toBeVisible();
  expect(screen.getByText("Message reading is not checked here.")).toBeVisible();
  expect(screen.getByText("Sending to existing CLI sessions is disabled.")).toBeVisible();
  fireEvent.change(select, { target: { value: "agy:cli:10:42:x" } });
  expect(screen.queryByText(/Connected to the local shared service/)).toBeNull();

  let resolveCheck!: (value: unknown) => void;
  rpc.mockReturnValueOnce(new Promise((resolve) => (resolveCheck = resolve)));
  fireEvent.click(check);
  expect(check).toBeDisabled();
  expect(screen.getByText("Checking…")).toBeVisible();
  resolveCheck({ status: "signature_pending" });
  await screen.findByText(/signature verification is still running/);
  expect(screen.getByText("Original window not verified.")).toBeVisible();
  expect(check).toBeEnabled();

  rpc.mockResolvedValueOnce({ status: "peer_unverified" });
  fireEvent.click(check);
  await screen.findByText(/Could not verify the local shared service/);
  expect(screen.getByText("Original window verified at the last check.")).toBeVisible();
  expect(screen.queryByText(/Connected to the local shared service/)).toBeNull();

  rpc.mockResolvedValueOnce({ status: "window_changed" });
  fireEvent.click(check);
  await screen.findByText(/window changed during verification/);
  expect(screen.getByText("Original window not verified.")).toBeVisible();

  rpc.mockRejectedValueOnce("unknown command with internal private detail");
  fireEvent.click(check);
  await screen.findByText(/Connection diagnostics unavailable/);
  expect(screen.queryByText(/private detail/)).toBeNull();
  expect(screen.queryByText("Original window not verified.")).toBeNull();

  rpc.mockResolvedValueOnce("shared");
  fireEvent.click(check);
  await screen.findByText(/Connection diagnostics unavailable/);
  expect(screen.queryByText(/Connected to the local shared service/)).toBeNull();
  expect(rpc).not.toHaveBeenCalledWith("check_agy_cli_connection", expect.anything());
  expect(screen.getByText("https://antigravity.google.com/r/A")).toBeVisible();
});
