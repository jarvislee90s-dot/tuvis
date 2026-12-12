import { act, cleanup, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { ApiError } from "@/mobile/api";
import { fetchOpenCodeView, type PublicNativeView } from "@/mobile/opencodeNativeApi";
import useOpenCodeNative from "@/mobile/useOpenCodeNative";

vi.mock("@/mobile/opencodeNativeApi", () => ({
  OPENCODE_NATIVE_EVENTS_PATH: "/opencode/events",
  fetchOpenCodeView: vi.fn(),
}));

const read = vi.mocked(fetchOpenCodeView);
const busy = () => new ApiError(503, "busy", { error: "OC_READ_BUSY" });

beforeEach(() => {
  vi.useFakeTimers();
  vi.stubGlobal("EventSource", undefined);
  read.mockReset();
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

it("aborts the final busy retry at the absolute deadline and keeps writes locked", async () => {
  let signal: AbortSignal | undefined;
  read
    .mockRejectedValueOnce(busy())
    .mockRejectedValueOnce(busy())
    .mockImplementation((_id, current) => {
      signal = current;
      return new Promise(() => {});
    });
  const { result } = renderHook(() => useOpenCodeNative("a", true));
  await act(async () => {
    await Promise.resolve();
  });
  await act(async () => {
    await vi.advanceTimersByTimeAsync(899);
  });
  expect(read).toHaveBeenCalledTimes(2);
  await act(async () => {
    await vi.advanceTimersByTimeAsync(1);
  });
  expect(read).toHaveBeenCalledTimes(3);
  expect(signal?.aborted).toBe(false);
  await act(async () => {
    await vi.advanceTimersByTimeAsync(4099);
  });
  expect(result.current).toMatchObject({ readBusy: true, readFailed: true, error: null });
  expect(signal?.aborted).toBe(false);
  await act(async () => {
    await vi.advanceTimersByTimeAsync(1);
  });
  expect(signal?.aborted).toBe(true);
  expect(result.current).toMatchObject({ readBusy: false, readFailed: true });
  expect(result.current.error?.data?.error).toBe("OC_READ_BUSY");
});

it("does not apply the previous generation deadline after switching sessions", async () => {
  read.mockImplementation(async (id) => {
    if (id === "a") throw busy();
    return { sessionId: id, revision: 1, bindingToken: "b" } as PublicNativeView;
  });
  const { result, rerender } = renderHook(({ id }) => useOpenCodeNative(id, true), {
    initialProps: { id: "a" },
  });
  await act(async () => {
    await Promise.resolve();
  });
  expect(result.current.readBusy).toBe(true);
  rerender({ id: "b" });
  await act(async () => {
    await Promise.resolve();
  });
  await act(async () => {
    await vi.advanceTimersByTimeAsync(6000);
  });
  expect(read.mock.calls.map(([id]) => id)).toEqual(["a", "b"]);
  expect(result.current).toMatchObject({ readBusy: false, readFailed: false, error: null });
});
