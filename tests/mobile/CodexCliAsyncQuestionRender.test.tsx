import { cleanup, render, renderHook, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { SessionMessage } from "@/mobile/api";
import { isProcessFoldable } from "@/mobile/message-fold";
import { useMessageRenderers } from "@/mobile/message-render";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

describe("Codex CLI request_user_input_async projection to renderer", () => {
  it("keeps projected questions visible in assistant order without a process row or answer card", () => {
    // This is the exact SessionMessage wire shape asserted from a real rollout line by
    // content.rs::codex_request_user_input_async_projects_readonly_questions_in_reading_order.
    // Rendering the DTO here covers the other half without mounting/editing SessionDetail.
    const projected: SessionMessage[] = ["提问前", "先选择哪个目录？", "是否继续？", "提问后"].map(
      (content, seq) => ({
        seq,
        role: "assistant",
        kind: "assistant",
        content,
        ts: 1_764_835_200_000 + seq,
        toolName: null,
        toolArgs: null,
        collapsed: false,
      })
    );
    expect(projected.every((message) => !isProcessFoldable(message))).toBe(true);

    const { result } = renderHook(() =>
      useMessageRenderers({ openFile: vi.fn(), files: new Set() })
    );
    const { container } = render(
      <div>
        {projected.map((message) => (
          <div key={message.seq}>{result.current.renderBody(message)}</div>
        ))}
      </div>
    );

    const bodies = Array.from(container.querySelectorAll('[data-testid^="assistant-message-"]'))
      .filter(
        (element) => !element.getAttribute("data-testid")?.startsWith("assistant-message-copy-")
      )
      .map((element) => element.textContent);
    expect(bodies).toEqual(["提问前", "先选择哪个目录？", "是否继续？", "提问后"]);
    expect(container.querySelector('[data-testid^="tool-args-"]')).toBeNull();
    expect(screen.queryByTestId("zcode-pending-card")).toBeNull();
    expect(screen.queryByRole("textbox")).toBeNull();
    expect(screen.queryByRole("radio")).toBeNull();
  });
});
