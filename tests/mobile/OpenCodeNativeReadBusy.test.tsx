import { act, cleanup, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { ApiError } from "@/mobile/api";
import { fetchOpenCodeView, type PublicNativeView } from "@/mobile/opencodeNativeApi";
import useOpenCodeNative, {
  OPENCODE_NATIVE_READ_BUSY_BACKOFF_MS,
  OPENCODE_NATIVE_READ_BUSY_WINDOW_MS,
} from "@/mobile/useOpenCodeNative";

vi.mock("@/mobile/opencodeNativeApi", () => ({
  OPENCODE_NATIVE_EVENTS_PATH: "/opencode/events",
  fetchOpenCodeView: vi.fn(),
}));

const read = vi.mocked(fetchOpenCodeView);
const busy = () => new ApiError(503, "busy", { error: "OC_READ_BUSY" });
const view = (sessionId: string, revision: number, bindingToken = "binding-a") =>
  ({ sessionId, revision, bindingToken }) as PublicNativeView;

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

async function flush() {
  await act(async () => {
    await Promise.resolve();
  });
}

async function advance(ms: number) {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(ms);
  });
}

it("retains the view and locks writes until two busy reads recover", async () => {
  const original = view("a", 1);
  const updated = view("a", 2);
  read
    .mockResolvedValueOnce(original)
    .mockRejectedValueOnce(busy())
    .mockRejectedValueOnce(busy())
    .mockResolvedValueOnce(updated);
  const { result } = renderHook(() => useOpenCodeNative("a", true));
  await flush();
  expect(result.current.view).toBe(original);
  await act(async () => result.current.refresh());
  for (const delay of OPENCODE_NATIVE_READ_BUSY_BACKOFF_MS.slice(0, 2)) {
    expect(result.current).toMatchObject({
      view: original,
      error: null,
      readBusy: true,
      readFailed: true,
    });
    await advance(delay);
  }
  expect(read).toHaveBeenCalledTimes(4);
  expect(result.current).toMatchObject({
    view: updated,
    error: null,
    readBusy: false,
    readFailed: false,
  });
});

it("reports a persistent busy error at the window boundary and stops retrying", async () => {
  read.mockRejectedValue(busy());
  const { result } = renderHook(() => useOpenCodeNative("a", true));
  await flush();
  await advance(OPENCODE_NATIVE_READ_BUSY_WINDOW_MS - 1);
  expect(result.current).toMatchObject({ error: null, readBusy: true, readFailed: true });
  await advance(1);
  expect(result.current.error?.data?.error).toBe("OC_READ_BUSY");
  expect(result.current).toMatchObject({ readBusy: false, readFailed: true });
  const count = read.mock.calls.length;
  await advance(OPENCODE_NATIVE_READ_BUSY_WINDOW_MS * 2);
  expect(read).toHaveBeenCalledTimes(count);
});

it.each([403, 409])("stops immediately when the first read returns %i", async (status) => {
  read.mockRejectedValue(new ApiError(status, "denied", { error: "DENIED" }));
  const { result } = renderHook(() => useOpenCodeNative("a", true));
  await flush();
  expect(result.current.error?.status).toBe(status);
  expect(result.current).toMatchObject({ readBusy: false, readFailed: true });
  await advance(OPENCODE_NATIVE_READ_BUSY_WINDOW_MS * 2);
  expect(read).toHaveBeenCalledTimes(1);
});

it.each([403, 409])("stops a busy retry when a subsequent read returns %i", async (status) => {
  read
    .mockRejectedValueOnce(busy())
    .mockRejectedValue(new ApiError(status, "denied", { error: "DENIED" }));
  const { result } = renderHook(() => useOpenCodeNative("a", true));
  await flush();
  expect(result.current.readBusy).toBe(true);
  await advance(OPENCODE_NATIVE_READ_BUSY_BACKOFF_MS[0]);
  expect(result.current.error?.status).toBe(status);
  expect(result.current).toMatchObject({ readBusy: false, readFailed: true });
  await advance(OPENCODE_NATIVE_READ_BUSY_WINDOW_MS * 2);
  expect(read).toHaveBeenCalledTimes(2);
});

it("cancels the old generation retry when the session changes", async () => {
  read.mockImplementation(async (sessionId) => {
    if (sessionId === "a") throw busy();
    return view(sessionId, 2);
  });
  const { result, rerender } = renderHook(({ session }) => useOpenCodeNative(session, true), {
    initialProps: { session: "a" },
  });
  await flush();
  expect(result.current.readBusy).toBe(true);
  rerender({ session: "b" });
  await flush();
  expect(result.current).toMatchObject({ view: view("b", 2), readBusy: false, readFailed: false });
  await advance(OPENCODE_NATIVE_READ_BUSY_WINDOW_MS * 2);
  expect(read.mock.calls.map(([session]) => session)).toEqual(["a", "b"]);
});

it("cancels the generation retry on unmount", async () => {
  read.mockRejectedValue(busy());
  const { result, unmount } = renderHook(() => useOpenCodeNative("a", true));
  await flush();
  expect(result.current.readBusy).toBe(true);
  unmount();
  await advance(OPENCODE_NATIVE_READ_BUSY_WINDOW_MS * 2);
  expect(read).toHaveBeenCalledTimes(1);
});

it("cancels the pending retry when reselecting a binding", async () => {
  read.mockRejectedValueOnce(busy()).mockResolvedValueOnce(view("a", 2, "binding-b"));
  const { result } = renderHook(() => useOpenCodeNative("a", true));
  await flush();
  expect(result.current.readBusy).toBe(true);
  let selected = false;
  await act(async () => {
    selected = await result.current.reselect("binding-b");
  });
  expect(selected).toBe(true);
  expect(result.current).toMatchObject({
    error: null,
    readBusy: false,
    readFailed: false,
    view: view("a", 2, "binding-b"),
  });
  await advance(OPENCODE_NATIVE_READ_BUSY_WINDOW_MS * 2);
  expect(read).toHaveBeenCalledTimes(2);
});

it("T12g2 F1 读忙重试跨复联采用最后一次真实失败，保留原截止时间", async () => {
  const old = busy();
  const latest = busy();
  read
    .mockRejectedValueOnce(old)
    .mockRejectedValueOnce(latest)
    .mockImplementation(() => new Promise(() => {}));
  const { result, rerender } = renderHook(
    (epoch) => useOpenCodeNative("a", true, undefined, null, undefined, "window", false, epoch),
    { initialProps: 0 }
  );
  await flush();
  rerender(1);
  expect(result.current.diagnosticFailure).toBeNull();
  expect(result.current.readFailed).toBe(true);
  await advance(OPENCODE_NATIVE_READ_BUSY_BACKOFF_MS[0]);
  expect(result.current.diagnosticFailure?.error).toBe(latest);
  expect(result.current.diagnosticFailure?.busy).toBe(true);
  await advance(OPENCODE_NATIVE_READ_BUSY_WINDOW_MS - OPENCODE_NATIVE_READ_BUSY_BACKOFF_MS[0]);
  expect(result.current.diagnosticFailure?.error).toBe(latest);
  expect(result.current.error).toBe(latest);
  expect(result.current.readBusy).toBe(false);
  expect(result.current.readFailed).toBe(true);
  expect(read).toHaveBeenCalledTimes(3);
});

it.each([403, 409])("T12g2 F1 过期 %i 隐去阶段仍锁文件和写入，当前暂错不能解锁", async (status) => {
  let reject!: (error: ApiError) => void;
  read
    .mockImplementationOnce(
      () =>
        new Promise((_resolve, fail) => {
          reject = fail;
        })
    )
    .mockRejectedValueOnce(new ApiError(500, "temporary"))
    .mockResolvedValueOnce(view("a", 2));
  const { result, rerender } = renderHook(
    (epoch) => useOpenCodeNative("a", true, undefined, null, undefined, "window", false, epoch),
    { initialProps: 0 }
  );
  rerender(1);
  await act(async () => reject(new ApiError(status, "denied", { error: "DENIED" })));
  expect(result.current.diagnosticFailure).toBeNull();
  expect(result.current.error?.status).toBe(status);
  expect(result.current.readFailed).toBe(true);
  expect(result.current.fileBindingInvalidated).toBe(true);
  await act(async () => result.current.refresh());
  expect(result.current.diagnosticFailure?.error.status).toBe(500);
  expect(result.current.fileBindingInvalidated).toBe(true);
  await act(async () => result.current.refresh());
  expect(result.current.readFailed).toBe(false);
  expect(result.current.fileBindingInvalidated).toBe(false);
  expect(read).toHaveBeenCalledTimes(3);
});
