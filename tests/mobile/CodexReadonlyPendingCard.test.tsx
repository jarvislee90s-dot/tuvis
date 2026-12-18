import { describe, expect, it, vi } from "vitest";
import { act, fireEvent, render, renderHook, screen } from "@testing-library/react";
import { CodexReadonlyPendingCard } from "@/mobile/CodexReadonlyPendingCard";
import { useCodexTurnControl } from "@/mobile/useCodexTurnControl";
import * as codexIpcApi from "@/mobile/codexIpcApi";
import type { PendingCardSnapshot } from "@/mobile/codexIpcApi";

describe("CodexReadonlyPendingCard", () => {
  const questionCard: PendingCardSnapshot = {
    id: "c1",
    source: "rollout_readonly",
    kind: "question",
    prompt: "Which target should we deploy?",
    options: [
      { label: "Staging", description: "Safe check" },
      { label: "Production" },
    ],
    allowsFreeInput: true,
  };

  const approvalCard: PendingCardSnapshot = {
    id: "ap1",
    source: "rollout_readonly",
    kind: "approval_notice",
    prompt: "rm -rf build/",
    allowsFreeInput: false,
  };

  it("renders read-only options without any submit/approve button and enables narrow Stop escape", () => {
    const onStop = vi.fn();
    render(
      <CodexReadonlyPendingCard
        cards={[questionCard]}
        stopEscape={{
          available: true,
          channel: "narrow_ui_stop",
          requiresAxPermission: false,
        }}
        onStopEscape={onStop}
      />
    );

    expect(screen.getByTestId("codex-readonly-pending-card")).toBeInTheDocument();
    expect(screen.getByText(/Read-only preview/)).toBeInTheDocument();
    expect(screen.getByText("Which target should we deploy?")).toBeInTheDocument();
    expect(screen.getByText("Staging")).toBeInTheDocument();
    expect(screen.getByText("Production")).toBeInTheDocument();
    expect(screen.queryByText(/mobile\.codex\.readonlyPending\./)).not.toBeInTheDocument();
    // 只有 1 个按钮：停止逃生按钮，绝无审批/提交/选项点击按钮
    const buttons = screen.getAllByRole("button");
    expect(buttons).toHaveLength(1);
    const stopBtn = screen.getByTestId("codex-readonly-stop-escape-btn");
    expect(stopBtn).not.toBeDisabled();
    expect(stopBtn.textContent).toContain("Stop current turn");
    fireEvent.click(stopBtn);
    expect(onStop).toHaveBeenCalledTimes(1);
  });

  it("shows explicit approval warning and disables Stop honestly when AX permission is missing", () => {
    render(
      <CodexReadonlyPendingCard
        cards={[approvalCard]}
        stopEscape={{
          available: false,
          channel: "none",
          reasonCode: "ax_permission_required",
          requiresAxPermission: true,
        }}
        onStopEscape={vi.fn()}
      />
    );

    expect(screen.getByTestId("codex-readonly-approval-warning").textContent).toContain(
      "never approve command execution"
    );
    expect(screen.getByText(/Accessibility permission is missing/)).toBeInTheDocument();
    expect(screen.queryByText(/mobile\.codex\.readonlyPending\./)).not.toBeInTheDocument();
    expect(screen.getByTestId("codex-readonly-stop-escape-btn")).toBeDisabled();
  });

  it("disables Stop when window is ambiguous", () => {
    render(
      <CodexReadonlyPendingCard
        cards={[questionCard]}
        stopEscape={{
          available: false,
          channel: "none",
          reasonCode: "ambiguous_window",
          requiresAxPermission: false,
        }}
        onStopEscape={vi.fn()}
      />
    );

    expect(screen.getByText(/Multiple indistinguishable target windows/)).toBeInTheDocument();
    expect(screen.getByTestId("codex-readonly-stop-escape-btn")).toBeDisabled();
  });

  it("useCodexTurnControl honors stopEscape from sendInfo when projection is null", async () => {
    const spy = vi.spyOn(codexIpcApi, "interruptCodexTurn").mockResolvedValueOnce({
      ok: true,
      uncertain: false,
      interruptedTurnId: null,
      expectedTurnId: null,
      channel: "narrow_ui_stop",
      interrupted: true,
      queuePaused: true,
    });
    const { result } = renderHook(() =>
      useCodexTurnControl(null, "sess-nq-1", undefined, {
        available: true,
        channel: "narrow_ui_stop",
        requiresAxPermission: false,
      })
    );
    expect(result.current.canStop).toBe(true);
    let stopOutcome: Awaited<ReturnType<typeof result.current.stop>> = null;
    await act(async () => {
      stopOutcome = await result.current.stop();
    });
    expect(spy).toHaveBeenCalledWith("sess-nq-1", undefined);
    expect(stopOutcome).toEqual({ kind: "interrupted", turnId: null });
    spy.mockRestore();
  });
});
