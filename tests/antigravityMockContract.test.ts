import { describe, expect, it } from "vitest";
import "@/tauri-mock";

type Invoke = (cmd: string, args?: Record<string, unknown>) => Promise<unknown>;
const internals = (window as unknown as { __TAURI_INTERNALS__?: { invoke: Invoke } })
  .__TAURI_INTERNALS__;
const invoke: Invoke = (cmd, args) => {
  if (!internals) throw new Error("tauri-mock not installed");
  return internals.invoke(cmd, args);
};

describe("Antigravity 浏览器 mock 预览修订契约", () => {
  it("apply_preset 区分缺失、空字符串与错误修订", async () => {
    const preview = (await invoke("preview_apply_preset", {})) as { previewRevision?: string };
    expect(preview.previewRevision).toBeTruthy();
    await expect(invoke("apply_preset", { toolId: "antigravity" })).rejects.toContain(
      "ANTIGRAVITY_PREVIEW_REQUIRED"
    );
    await expect(
      invoke("apply_preset", { toolId: "antigravity", previewRevision: "" })
    ).rejects.toContain("ANTIGRAVITY_PREVIEW_STALE");
    await expect(
      invoke("apply_preset", { toolId: "antigravity", previewRevision: "wrong" })
    ).rejects.toContain("ANTIGRAVITY_PREVIEW_STALE");
    await expect(
      invoke("apply_preset", {
        toolId: "antigravity",
        previewRevision: preview.previewRevision,
      })
    ).resolves.toMatchObject({ cleanupWarnings: [] });
  });

  it("restore_preset 区分缺失、空字符串与错误修订", async () => {
    const preview = (await invoke("preview_antigravity_restore")) as { previewRevision?: string };
    expect(preview.previewRevision).toBeTruthy();
    await expect(invoke("restore_preset", { toolId: "antigravity" })).rejects.toContain(
      "ANTIGRAVITY_PREVIEW_REQUIRED"
    );
    await expect(
      invoke("restore_preset", { toolId: "antigravity", previewRevision: "" })
    ).rejects.toContain("ANTIGRAVITY_PREVIEW_STALE");
    await expect(
      invoke("restore_preset", { toolId: "antigravity", previewRevision: "wrong" })
    ).rejects.toContain("ANTIGRAVITY_PREVIEW_STALE");
    await expect(
      invoke("restore_preset", {
        toolId: "antigravity",
        previewRevision: preview.previewRevision,
      })
    ).resolves.toMatchObject({ cleanupWarnings: [] });
  });
});
