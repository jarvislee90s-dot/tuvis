// 2026-12-08 用户口径：发送「已确认/已定案」不再有常驻绿色回执条，回执槽只剩
// 失败/被拒/未确认的提示。测试改用面板根节点上的 `data-receipt-kind` 观测收敛态
// ——它只描述面板当前回执种类，不是任何可见提示。
import { waitFor } from "@testing-library/react";

/** 当前（或指定容器内）原生面板的回执种类；未挂载时 null。 */
export function panelReceiptKind(scope: ParentNode = document): string | null {
  const panel = scope.querySelector<HTMLElement>('[data-testid="opencode-native-panel"]');
  return panel?.getAttribute("data-receipt-kind") ?? null;
}

/** 等到回执收敛到指定种类（默认 confirmed）。 */
export async function expectReceipt(
  state: "confirmed" | "settled" = "confirmed",
  scope: ParentNode = document
): Promise<HTMLElement> {
  await waitFor(() => {
    const panel = scope.querySelector<HTMLElement>(
      `[data-testid="opencode-native-panel"][data-receipt-kind="${state}"]`
    );
    if (panel === null) throw new Error(`receipt not ${state}`);
  });
  return scope.querySelector<HTMLElement>('[data-testid="opencode-native-panel"]')!;
}
