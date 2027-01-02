import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import i18n from "@/i18n";
import {
  WindowsCodexStopConfirmation,
  WindowsCodexStopAttemptCard,
  WindowsCodexStopStatus,
} from "@/mobile/WindowsCodexStopPanel";
import type { useWindowsCodexStop } from "@/mobile/useWindowsCodexStop";

type Control = ReturnType<typeof useWindowsCodexStop>;
function control(over: Partial<Control> = {}): Control {
  return {
    canStop: true,
    stopping: false,
    confirmation: null,
    result: null,
    attemptFresh: true,
    confirmStop: vi.fn(),
    openStopConfirmation: vi.fn(),
    cancelStopConfirmation: vi.fn(),
    reconcile: vi.fn(),
    resume: vi.fn(),
    refresh: vi.fn(),
    attemptBusy: false,
    ...over,
  } as Control;
}
const target = {
  hostId: "h",
  sessionId: "s",
  turnId: "t1",
  channel: "desktop_ipc" as const,
  generationDigest: "g",
  token: "ticket",
  expiresAtMs: 123,
};
const attempt = {
  hostId: "h",
  sessionId: "s",
  turnId: "t1",
  attemptId: "a",
  revision: 2,
  channel: "desktop_ipc" as const,
  phase: "accepted" as const,
  dispatchDone: true,
  reasonCode: "",
  canReconcile: true,
  canResume: false,
};
afterEach(cleanup);

describe("stop239 product stop panels", () => {
  it("asks for explicit confirmation of original turn, with independent cancel", async () => {
    await i18n.changeLanguage("en");
    const c = control({ confirmation: target });
    render(<WindowsCodexStopConfirmation control={c} />);
    expect(screen.getByRole("alertdialog")).toHaveTextContent("t1");
    expect(c.confirmStop).not.toHaveBeenCalled();
    fireEvent.click(screen.getByTestId("windows-stop-cancel"));
    expect(c.cancelStopConfirmation).toHaveBeenCalledTimes(1);
    expect(c.confirmStop).not.toHaveBeenCalled();
    fireEvent.click(screen.getByTestId("windows-stop-confirm"));
    expect(c.confirmStop).toHaveBeenCalledTimes(1);
  });
  it("focuses Cancel on open and Escape cancels without a send", async () => {
    await i18n.changeLanguage("en");
    const c = control({ confirmation: target });
    render(<WindowsCodexStopConfirmation control={c} />);
    const cancel = screen.getByTestId("windows-stop-cancel");
    expect(cancel).toHaveFocus();
    fireEvent.keyDown(cancel, { key: "Escape" });
    expect(c.cancelStopConfirmation).toHaveBeenCalledTimes(1);
    expect(c.confirmStop).not.toHaveBeenCalled();
  });
  it("accepted is not interrupted, and uncertain never offers resume", async () => {
    await i18n.changeLanguage("en");
    const c = control({ attempt, queuePaused: true });
    const { rerender } = render(<WindowsCodexStopAttemptCard control={c} />);
    expect(screen.getByTestId("windows-stop-attempt")).toHaveTextContent("Stop request accepted");
    expect(screen.queryByTestId("windows-stop-resume")).toBeNull();
    fireEvent.click(screen.getByTestId("windows-stop-reconcile"));
    expect(c.reconcile).toHaveBeenCalledTimes(1);
    rerender(
      <WindowsCodexStopAttemptCard
        control={control({ attempt: { ...attempt, phase: "uncertain", canResume: true } })}
      />
    );
    expect(screen.queryByTestId("windows-stop-resume")).toBeNull();
    rerender(<WindowsCodexStopAttemptCard control={control({ result: "uncertain" })} />);
    expect(screen.getByTestId("windows-stop-attempt")).toHaveTextContent("may have been sent");
    expect(screen.queryByTestId("windows-stop-resume")).toBeNull();
  });
  it("verified terminal and explicit resume, preserves other pauses", async () => {
    await i18n.changeLanguage("en");
    const c = control({
      attempt: { ...attempt, phase: "terminal_verified", canResume: true },
      queuePaused: true,
      queuePauseKnown: true,
    });
    const { rerender } = render(<WindowsCodexStopAttemptCard control={c} />);
    expect(screen.getByTestId("windows-stop-attempt")).toHaveTextContent(
      "Whether Stop worked is unverified"
    );
    fireEvent.click(screen.getByTestId("windows-stop-resume"));
    expect(c.resume).toHaveBeenCalledTimes(1);
    rerender(
      <WindowsCodexStopAttemptCard
        control={control({
          attempt: { ...attempt, phase: "resumed" },
          queuePaused: true,
          queuePauseKnown: true,
        })}
      />
    );
    expect(screen.getByTestId("windows-stop-attempt")).toHaveTextContent("Queue is still paused");
  });
  it("shows a usable recovery path instead of suggesting Resume with a damaged guard", async () => {
    await i18n.changeLanguage("en");
    const c = control({
      attempt: { ...attempt, phase: "interrupted", canResume: false, canReconcile: false },
      reasonCode: "stop_local_guard_unavailable",
    });
    render(<WindowsCodexStopAttemptCard control={c} />);
    expect(screen.queryByTestId("windows-stop-resume")).toBeNull();
    expect(screen.queryByText(/Resume only the Stop-specific/)).toBeNull();
    expect(screen.getByTestId("windows-stop-attempt")).toHaveTextContent(
      "another already-authorized device"
    );
    fireEvent.click(screen.getByTestId("windows-stop-attempt-refresh"));
    expect(c.refresh).toHaveBeenCalledTimes(1);
    expect(c.resume).not.toHaveBeenCalled();
  });
  it("unconfirmed resume keeps the verified turn evidence but offers no repeat resume", async () => {
    await i18n.changeLanguage("en");
    const c = control({
      attempt: { ...attempt, phase: "terminal_verified", canResume: true },
      result: "uncertain",
      queuePaused: true,
      queuePauseKnown: false,
    });
    render(<WindowsCodexStopAttemptCard control={c} />);
    expect(screen.getByTestId("windows-stop-attempt")).toHaveTextContent(
      "Resume result is unconfirmed."
    );
    expect(screen.queryByTestId("windows-stop-resume")).toBeNull();
  });
  it("conservative timeout pause is unknown, read-only cannot send resume or reconcile", async () => {
    await i18n.changeLanguage("zh");
    const c = control({
      attempt: { ...attempt, phase: "interrupted", canResume: true },
      queuePaused: true,
      queuePauseKnown: false,
    });
    render(<WindowsCodexStopAttemptCard control={c} readOnly />);
    expect(screen.getByTestId("windows-stop-attempt")).toHaveTextContent(
      "当前实际队列暂停状态尚未核实"
    );
    expect(screen.getByTestId("windows-stop-attempt")).toHaveTextContent("已核实原回合中断");
    expect(screen.getByTestId("windows-stop-reconcile")).toBeDisabled();
    expect(screen.getByTestId("windows-stop-resume")).toBeDisabled();
    fireEvent.click(screen.getByTestId("windows-stop-reconcile"));
    fireEvent.click(screen.getByTestId("windows-stop-resume"));
    expect(c.reconcile).not.toHaveBeenCalled();
    expect(c.resume).not.toHaveBeenCalled();
  });
  it("stop239 stale cross-device attempt clearly labels historical state and offers only refresh", async () => {
    await i18n.changeLanguage("zh");
    const c = control({
      attempt: { ...attempt, phase: "terminal_verified", canResume: true, canReconcile: true },
      attemptFresh: false,
      queuePaused: true,
      queuePauseKnown: false,
    });
    const { rerender } = render(<WindowsCodexStopAttemptCard control={c} />);
    expect(screen.getByTestId("windows-stop-attempt")).toHaveTextContent(
      "最近一次已知状态，当前无法核实"
    );
    expect(screen.getByTestId("windows-stop-attempt")).toHaveTextContent(
      "当前实际队列暂停状态尚未核实"
    );
    expect(screen.queryByText("仅恢复本次停止的专属保护，其他暂停及屏障继续有效。")).toBeNull();
    expect(screen.queryByTestId("windows-stop-resume")).toBeNull();
    expect(screen.queryByTestId("windows-stop-reconcile")).toBeNull();
    fireEvent.click(screen.getByTestId("windows-stop-attempt-refresh"));
    expect(c.refresh).toHaveBeenCalledTimes(1);
    expect(c.resume).not.toHaveBeenCalled();
    expect(c.reconcile).not.toHaveBeenCalled();
    rerender(
      <WindowsCodexStopAttemptCard
        control={control({
          attempt: { ...attempt, phase: "resumed" },
          attemptFresh: false,
          queuePaused: false,
          queuePauseKnown: true,
        })}
      />
    );
    expect(screen.getByTestId("windows-stop-attempt")).toHaveTextContent("本次停止专属暂停已解除");
    expect(screen.queryByText(/最近一次已知状态，当前无法核实/)).toBeNull();
  });
  it("stop239 a verified different new turn never proves earlier Stop outcome", async () => {
    await i18n.changeLanguage("zh");
    const c = control({ canStop: true, previousStopTurnId: "t1" });
    render(<WindowsCodexStopStatus control={c} />);
    expect(screen.getByTestId("windows-stop-previous-turn")).toHaveTextContent(
      "新回合已核实。此读数不证明上一回合 t1 曾被停止"
    );
    expect(screen.queryByTestId("windows-stop-attempt")).toBeNull();
    expect(screen.queryByTestId("windows-stop-resume")).toBeNull();
  });
  it.each([
    ["claimed", "stop_claimed_unverified", "停止请求可能已发送"],
    ["accepted", "stop_accepted_unverified", "停止请求已受理"],
    ["uncertain", "stop_dispatch_uncertain", "停止请求可能已发送"],
    ["interrupted", "stop_interrupt_verified", "已核实原回合中断"],
    ["terminal_verified", "stop_terminal_only", "本轮已结束"],
    ["resumed", "stop_queue_resumed", "本次停止专属暂停已解除"],
  ] as const)(
    "stop239 actual %s ledger reason does not present normal receipt as a failure",
    async (phase, reasonCode, text) => {
      await i18n.changeLanguage("zh");
      render(
        <WindowsCodexStopAttemptCard
          control={control({
            attempt: { ...attempt, phase, reasonCode },
            reasonCode,
            queuePauseKnown: true,
            queuePaused: false,
          })}
        />
      );
      expect(screen.getByTestId("windows-stop-attempt")).toHaveTextContent(text);
      expect(screen.getByTestId("windows-stop-attempt")).not.toHaveTextContent("远程停止暂不可用");
    }
  );
  it("stop239 genuine attempt refusal remains actionable", async () => {
    await i18n.changeLanguage("zh");
    render(
      <WindowsCodexStopAttemptCard
        control={control({
          attempt: { ...attempt, phase: "terminal_verified", reasonCode: "stop_terminal_only" },
          reasonCode: "stop_resume_not_verified",
        })}
      />
    );
    expect(screen.getByTestId("windows-stop-attempt")).toHaveTextContent("恢复需核实原回合已结束");
  });
  it.each([
    ["en", "This Resume did not change the queue"],
    ["zh", "本次恢复没有改变队列"],
  ] as const)(
    "reports the proved non-applied Resume in %s while waiting for a fresh eligible read",
    async (language, copy) => {
      await i18n.changeLanguage(language);
      const a = { ...attempt, phase: "interrupted" as const, canResume: true, canReconcile: false };
      const c = control({
        attempt: a,
        attemptFresh: false,
        queuePaused: true,
        resumeNotApplied: true,
      });
      const { rerender } = render(<WindowsCodexStopAttemptCard control={c} />);
      expect(screen.getByTestId("windows-stop-attempt")).toHaveTextContent(copy);
      expect(screen.queryByTestId("windows-stop-resume")).toBeNull();
      fireEvent.click(screen.getByTestId("windows-stop-attempt-refresh"));
      expect(c.refresh).toHaveBeenCalledTimes(1);
      expect(c.resume).not.toHaveBeenCalled();
      rerender(<WindowsCodexStopAttemptCard control={{ ...c, attemptFresh: true }} />);
      expect(screen.getByTestId("windows-stop-attempt")).toHaveTextContent(copy);
      fireEvent.click(screen.getByTestId("windows-stop-resume"));
      expect(c.resume).toHaveBeenCalledTimes(1);
    }
  );
  it("unsupported UIA shows honest next step and only a read-only refresh", async () => {
    await i18n.changeLanguage("zh");
    const c = control({ canStop: false, reasonCode: "stop_windows_profile_unverified" });
    render(<WindowsCodexStopStatus control={c} />);
    expect(screen.getByTestId("windows-stop-status")).toHaveTextContent(
      "尚未完成此 Windows 版本的停止控件验证"
    );
    fireEvent.click(screen.getByTestId("windows-stop-refresh"));
    expect(c.refresh).toHaveBeenCalledTimes(1);
    expect(c.confirmStop).not.toHaveBeenCalled();
  });
});
