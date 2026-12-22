import { fireEvent, render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import "@/i18n";
import { AntigravityQuota } from "@/components/usage/AntigravityQuota";
import { invoke } from "@tauri-apps/api/core";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

it("checks only on demand, shows shared windows once and clears unverified account data", async () => {
  const reset = Date.parse("2030-12-21T13:05:05Z");
  const rpc = vi.mocked(invoke);
  rpc.mockResolvedValueOnce({
    updatedAt: Date.now(),
    groups: [
      {
        name: "Shared pool",
        models: ["Alpha", "Beta"],
        buckets: [
          { window: "weekly", remainingFraction: 0.9157, resetTime: reset },
          { window: "5h", remainingFraction: 1, resetTime: null },
        ],
      },
    ],
  });
  render(<AntigravityQuota />);
  expect(rpc).not.toHaveBeenCalled();
  const button = screen.getByRole("button", { name: "Refresh quota" });
  fireEvent.click(button);
  expect(button).toBeDisabled();
  expect(await screen.findByText("91.57% remaining")).toBeInTheDocument();
  expect(rpc).toHaveBeenCalledWith("refresh_antigravity_quota");
  expect(screen.getByText("100% remaining")).toBeInTheDocument();
  expect(screen.getByText("Alpha · Beta")).toBeInTheDocument();
  expect(screen.getByText(/Resets at/)).toHaveTextContent(new Date(reset).toLocaleString("en"));
  rpc.mockRejectedValueOnce("signedOut");
  fireEvent.click(button);
  expect(screen.queryByText("Shared pool")).toBeNull();
  expect(await screen.findByRole("alert")).toHaveTextContent("CLI signed out");
  expect(screen.queryByText(/remaining/)).toBeNull();
  expect(screen.getByText(/Last successful check/)).toBeInTheDocument();
  rpc.mockRejectedValueOnce("private@example.com");
  fireEvent.click(button);
  expect(await screen.findByRole("alert")).toHaveTextContent("Cannot check quota");
  expect(screen.queryByText(/private@example/)).toBeNull();
});
