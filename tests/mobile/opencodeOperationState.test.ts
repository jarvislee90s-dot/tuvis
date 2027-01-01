import { expect, it } from "vitest";
import { operationState } from "@/mobile/opencodeOperationState";

it("逐操作区分隐藏、暂不可用和可执行", () => {
  const yes = { compatibility: "supported", allowed: true } as const;
  expect(operationState(undefined, true, true)).toBe("hidden");
  expect(operationState({ ...yes, compatibility: "unknown" }, true, true)).toBe("hidden");
  expect(operationState({ ...yes, compatibility: "unsupported" }, true, true)).toBe("hidden");
  expect(operationState(yes, false, true)).toBe("hidden");
  expect(operationState(yes, true, false)).toBe("disabled");
  expect(operationState({ ...yes, allowed: false }, true, true)).toBe("disabled");
  expect(operationState(yes, true, true)).toBe("enabled");
});
