import { render, screen, within } from "@testing-library/react";
import { beforeAll, afterAll, describe, expect, it, vi } from "vitest";
import i18n from "@/i18n";
import ZcodeLocalQueuePanel from "@/mobile/ZcodeLocalQueuePanel";
import type { LocalQueueView } from "@/lib/api/zcodeControl";
import { pinZhNavigator } from "./pinZhNavigator";

let unpinZh: () => void;
beforeAll(async () => {
  unpinZh = await pinZhNavigator();
});
afterAll(() => unpinZh());

const view = (overrides: Partial<LocalQueueView> = {}): LocalQueueView => ({
  sessionId: "s1",
  version: 4,
  autoDrain: true,
  pauseReason: null,
  items: [
    {
      itemId: "i1",
      itemVersion: 1,
      state: "queued",
      position: 1,
      textPreview: "第一条",
      hasAttachments: false,
    },
    {
      itemId: "i2",
      itemVersion: 1,
      state: "queued",
      position: 2,
      textPreview: "第二条",
      hasAttachments: true,
    },
  ],
  recoverableEdits: [],
  ...overrides,
});

const noop = vi.fn();

describe("ZcodeLocalQueuePanel", () => {
  it("local_queue_has_index_preview_and_three_shared_action_labels", () => {
    render(
      <ZcodeLocalQueuePanel
        view={view()}
        busy={false}
        jump="interrupt"
        onPrioritize={noop}
        onEdit={noop}
        onRetract={noop}
        onResume={noop}
      />
    );
    const rows = screen.getAllByTestId("zcode-local-item");
    expect(rows).toHaveLength(2);
    expect(screen.getByTestId("zcode-local-queue").getAttribute("data-jump-path")).toBe(
      "interrupt"
    );
    expect(within(rows[0]).getByText("第 1 条")).toBeVisible();
    expect(within(rows[0]).getByText("第一条")).toBeVisible();
    // 共享队列词汇（T11）：插队 / 撤回 / 编辑。
    expect(within(rows[0]).getByRole("button", { name: "立即发送" })).toBeEnabled();
    expect(within(rows[0]).getByRole("button", { name: "修改" })).toBeEnabled();
    expect(within(rows[0]).getByRole("button", { name: "撤回" })).toBeEnabled();
    expect(within(rows[1]).getByText("第 2 条")).toBeVisible();
  });

  it("default_jump_is_safe_unsupported", () => {
    // 缺省不得宣称宿主已验证插队：忘记传 jump = 插队禁用 + 明确原因。
    render(
      <ZcodeLocalQueuePanel
        view={view()}
        busy={false}
        onPrioritize={noop}
        onEdit={noop}
        onRetract={noop}
        onResume={noop}
      />
    );
    const panel = screen.getByTestId("zcode-local-queue");
    expect(panel.getAttribute("data-jump-path")).toBe("unsupported");
    expect(screen.getByTestId("zcode-local-queue-jump-blocked")).toBeVisible();
    const row = screen.getAllByTestId("zcode-local-item")[0];
    expect(within(row).getByRole("button", { name: "立即发送" })).toBeDisabled();
    // 撤回/编辑不依赖 jump，仍可用。
    expect(within(row).getByRole("button", { name: "修改" })).toBeEnabled();
    expect(within(row).getByRole("button", { name: "撤回" })).toBeEnabled();
  });

  it("paused_queue_shows_resume_and_keeps_all_rows", () => {
    render(
      <ZcodeLocalQueuePanel
        view={view({ autoDrain: false, pauseReason: "manual_stop" })}
        busy={false}
        jump="interrupt"
        onPrioritize={noop}
        onEdit={noop}
        onRetract={noop}
        onResume={noop}
      />
    );
    expect(screen.getByText(i18n.t("mobile.zcodeControl.localQueuePaused"))).toBeVisible();
    expect(screen.getAllByTestId("zcode-local-item")).toHaveLength(2);
    expect(
      screen.getByRole("button", { name: i18n.t("mobile.zcodeControl.localQueueResume") })
    ).toBeEnabled();
  });

  it("busy_disables_every_write_button", () => {
    render(
      <ZcodeLocalQueuePanel
        view={view()}
        busy
        onPrioritize={noop}
        onEdit={noop}
        onRetract={noop}
        onResume={noop}
      />
    );
    for (const button of screen.getAllByRole("button")) expect(button).toBeDisabled();
  });

  it("unknown_item_stays_visible_but_is_not_editable", () => {
    render(
      <ZcodeLocalQueuePanel
        view={view({
          items: [
            {
              itemId: "unknown-1",
              itemVersion: 2,
              state: "unknown",
              position: 1,
              textPreview: "停止结果待确认",
              hasAttachments: false,
            },
          ],
        })}
        busy={false}
        onPrioritize={noop}
        onEdit={noop}
        onRetract={noop}
        onResume={noop}
      />
    );
    expect(screen.getByTestId("zcode-local-item")).toBeVisible();
    expect(screen.getByTestId("zcode-local-item-state").getAttribute("data-state")).toBe("unknown");
    expect(screen.getByRole("button", { name: "立即发送" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "修改" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "撤回" })).toBeDisabled();
  });

  it("dispatching_and_failed_rows_are_state_only", () => {
    render(
      <ZcodeLocalQueuePanel
        view={view({
          items: [
            {
              itemId: "sending-1",
              itemVersion: 3,
              state: "dispatching",
              position: 0,
              textPreview: "发送中",
              hasAttachments: false,
            },
            {
              itemId: "failed-1",
              itemVersion: 2,
              state: "failed",
              position: 0,
              textPreview: "已失败",
              hasAttachments: false,
            },
          ],
        })}
        busy={false}
        onPrioritize={noop}
        onEdit={noop}
        onRetract={noop}
        onResume={noop}
      />
    );
    const rows = screen.getAllByTestId("zcode-local-item");
    expect(rows).toHaveLength(2);
    const states = screen
      .getAllByTestId("zcode-local-item-state")
      .map((node) => node.getAttribute("data-state"));
    expect(states).toEqual(["dispatching", "failed"]);
    // 未待发条目只呈现状态：任何逐项写入口都不得出现为可用。
    for (const row of rows) {
      for (const button of within(row).getAllByRole("button")) expect(button).toBeDisabled();
    }
  });

  it("unsupported_jump_disables_only_the_steer_entry_with_visible_reason", () => {
    const reason = i18n.t("mobile.zcodeControl.localQueueJumpInterruptUnavailable");
    render(
      <ZcodeLocalQueuePanel
        view={view()}
        busy={false}
        jump="unsupported"
        jumpBlockedReason={reason}
        onPrioritize={noop}
        onEdit={noop}
        onRetract={noop}
        onResume={noop}
      />
    );
    expect(screen.getByTestId("zcode-local-queue").getAttribute("data-jump-path")).toBe(
      "unsupported"
    );
    const blocked = screen.getByTestId("zcode-local-queue-jump-blocked");
    expect(blocked).toHaveTextContent(reason);
    const rows = screen.getAllByTestId("zcode-local-item");
    const steer = within(rows[0]).getByRole("button", { name: "立即发送" });
    expect(steer).toBeDisabled();
    expect(steer.getAttribute("title")).toBe(reason);
    // 撤回/编辑不受插队能力门影响（它们不终止任何回合）。
    expect(within(rows[0]).getByRole("button", { name: "修改" })).toBeEnabled();
    expect(within(rows[0]).getByRole("button", { name: "撤回" })).toBeEnabled();
  });

  it("review_required_blocks_jump_but_keeps_edit_and_retract", () => {
    render(
      <ZcodeLocalQueuePanel
        view={view()}
        busy={false}
        reviewRequired
        onPrioritize={noop}
        onEdit={noop}
        onRetract={noop}
        onResume={noop}
      />
    );
    expect(screen.getByTestId("zcode-local-queue-review-required")).toBeVisible();
    const row = screen.getAllByTestId("zcode-local-item")[0];
    const steer = within(row).getByRole("button", { name: "立即发送" });
    expect(steer).toBeDisabled();
    expect(steer.getAttribute("title")).toBe(
      i18n.t("mobile.zcodeControl.localQueueReviewRequired")
    );
    expect(within(row).getByRole("button", { name: "修改" })).toBeEnabled();
    expect(within(row).getByRole("button", { name: "撤回" })).toBeEnabled();
  });

  it("recoverable_edit_has_explicit_recover_button", () => {
    render(
      <ZcodeLocalQueuePanel
        view={view({ recoverableEdits: [{ requestId: "edit-1", itemId: "i1", expiresAtMs: 1 }] })}
        busy={false}
        onPrioritize={noop}
        onEdit={noop}
        onRetract={noop}
        onResume={noop}
        onRecoverEdit={noop}
      />
    );
    expect(screen.getByRole("button", { name: "恢复编辑" })).toBeEnabled();
  });
});
