import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { clearAgyMarkers, recall, readTracking } from "@/mobile/antigravity/markers";
import { clearDrafts } from "@/mobile/antigravity/drafts";
import i18n from "@/i18n";
import { body, receipt, marker, original, detail, readOnly } from "../browser/agy-auto-read";

let network: ReturnType<typeof readOnly>;
beforeEach(async () => {
  await i18n.changeLanguage("zh");
  vi.useFakeTimers();
  vi.spyOn(window, "open").mockReturnValue(null);
  vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(() => {});
});
afterEach(() => {
  cleanup();
  clearAgyMarkers();
  clearDrafts();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  const navigated = vi.mocked(HTMLAnchorElement.prototype.click).mock.calls.length;
  vi.restoreAllMocks();
  expect(navigated).toBe(0);
  expect(network.blocked).toEqual([]);
});
async function tick(ms = 0) {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(ms);
  });
  expect(window.open).not.toHaveBeenCalled();
}
function times(kind = "A") {
  return network.calls.filter((c) => c.kind === kind).map((c) => c.ms);
}
async function mount(read: Parameters<typeof readOnly>[0]) {
  network = readOnly(read);
  vi.stubGlobal("fetch", network.fetch);
  const page = render(detail());
  await tick();
  fireEvent.change(screen.getByRole("textbox"), { target: { value: "local draft" } });
  check(2);
  return page;
}
function check(count: number, id = "A") {
  const area = within(screen.getByTestId("message-area"));
  expect(area.getAllByRole("article")).toHaveLength(count);
  for (let n = 1; n <= count; n++) {
    const node = area.getByTestId("msg-" + n);
    expect(node.tagName).toBe("ARTICLE");
    expect(node.hasAttribute("data-agy-answer")).toBe(n % 2 === 0);
    expect(
      area.getByText(id + "-" + (n % 2 ? "user" : "assistant") + "-" + n).closest("article")
    ).toBe(node);
  }
}
function pending() {
  expect(screen.getByTestId("agy-confirm-observed")).toBeEnabled();
  expect(screen.getByRole("button", { name: "发送" })).toBeDisabled();
  expect(screen.getByRole("textbox")).toHaveValue("local draft");
  expect(recall(marker)).toBe(original);
  expect(readTracking(marker)).toMatchObject({ id: original, state: "observed" });
}
it.each([30000, 130000])("正文独立读回，回答迟至 %i ms，无需焦点、手刷或核销", async (delay) => {
  await mount((kind, ms) =>
    kind === "receipt"
      ? receipt(ms ? "observed" : "checking")
      : body(ms >= delay ? 4 : ms >= 8000 ? 3 : 2)
  );
  await tick(1000);
  pending();
  check(2);
  for (let at = 11000; at < delay + 30000; at += 10000) {
    await tick(10000);
    check(at < delay ? 3 : 4);
    pending();
  }
  expect(times("receipt")).toEqual([0, 1000]);
  const reads = times();
  expect(reads.slice(1).every((t, i) => i === 0 || t - reads[i] === 10000)).toBe(true);
});
it("首次 observed 立即补读已就绪的问答，重复回执不会再次触发", async () => {
  await mount((kind, ms) =>
    kind === "receipt" ? receipt(ms ? "observed" : "checking") : body(ms ? 4 : 2)
  );
  await tick(1000);
  pending();
  expect(times()).toEqual([0, 1000]);
  check(4);
  await tick(100);
  fireEvent.focus(window);
  await tick();
  expect(times()).toEqual([0, 1000, 1100]);
  expect(times("receipt")).toEqual([0, 1000, 1100]);
  pending();
});
function delayed() {
  let release!: (response: Response) => void;
  const result = new Promise<Response>((resolve) => {
    release = resolve;
  });
  return { result, release };
}
it("旧正文跨恢复迟到，首次观察只排一次补读，不取消或并发读取", async () => {
  const stale = delayed();
  const lateReceipt = delayed();
  await mount((kind, ms) =>
    kind === "receipt"
      ? ms
        ? lateReceipt.result
        : receipt("checking")
      : ms === 1000
        ? stale.result
        : body(ms ? 4 : 2)
  );
  await tick(1000);
  fireEvent.focus(window);
  fireEvent.online(window);
  await tick();
  lateReceipt.release(receipt("observed"));
  await tick();
  pending();
  check(2);
  expect(times()).toEqual([0, 1000]);
  await tick(100);
  stale.release(body(2));
  await tick();
  expect(times()).toEqual([0, 1000, 1100]);
  expect(times("receipt")).toEqual([0, 1000]);
  check(4);
  pending();
});
it.each(["hidden", "offline", "blur"])(
  "%s 后恢复，正文一次 503 后继续读回，保留原动作",
  async (mode) => {
    let fail = false;
    let count = 2;
    await mount((kind, ms) => {
      if (kind === "receipt") return receipt(ms ? "observed" : "checking");
      if (fail) {
        fail = false;
        return new Response(null, { status: 503 });
      }
      return body(count);
    });
    await tick(1000);
    pending();
    const hidden = vi.spyOn(document, "hidden", "get");
    const online = vi.spyOn(navigator, "onLine", "get");
    if (mode === "hidden") {
      hidden.mockReturnValue(true);
      fireEvent(document, new Event("visibilitychange"));
    } else if (mode === "offline") {
      online.mockReturnValue(false);
      fireEvent.offline(window);
    } else fireEvent.blur(window);
    count = 3;
    await tick(11000);
    check(mode === "blur" ? 3 : 2);
    const before = times().length;
    fail = true;
    if (mode === "hidden") {
      hidden.mockReturnValue(false);
      fireEvent(document, new Event("visibilitychange"));
    } else if (mode === "offline") {
      online.mockReturnValue(true);
      fireEvent.online(window);
    } else fireEvent.focus(window);
    await tick();
    expect(times()).toHaveLength(before + 1);
    expect(times("receipt").at(-1)).toBe(12000);
    check(mode === "blur" ? 3 : 2);
    count = 4;
    await tick(10000);
    check(4);
    pending();
  }
);
it("A 的正文和回执跨切卡迟到，不混入 B 或触发 B 的补读", async () => {
  const stale = delayed(),
    late = delayed();
  const page = await mount((kind, ms) =>
    kind === "receipt"
      ? ms
        ? late.result
        : receipt("checking")
      : kind === "B"
        ? body(2, "B")
        : ms
          ? stale.result
          : body(2)
  );
  await tick(1000);
  fireEvent.focus(window);
  await tick();
  expect(times()).toEqual([0, 1000]);
  expect(times("receipt")).toEqual([0, 1000]);
  page.rerender(detail("B"));
  await tick();
  late.release(receipt("observed"));
  stale.release(body(4));
  await tick();
  check(2, "B");
  expect(times("B")).toEqual([1000]);
  expect(screen.queryByTestId("agy-confirm-observed")).toBeNull();
  expect(recall(marker)).toBe(original);
});
it("不属于原动作的 observed 不触发额外读取", async () => {
  await mount((kind, ms) =>
    kind === "receipt" ? (ms ? receipt("observed", "foreign") : receipt("checking")) : body(2)
  );
  await tick(1000);
  expect(times()).toEqual([0]);
  expect(screen.queryByTestId("agy-confirm-observed")).toBeNull();
});
it("回到同一张卡只恢复本来的两路读取，不因既有 observed 再补读", async () => {
  const page = await mount((kind, ms) =>
    kind === "receipt"
      ? receipt(ms ? "observed" : "checking")
      : body(ms && kind === "A" ? 4 : 2, kind)
  );
  await tick(1000);
  pending();
  check(4);
  page.rerender(detail("B"));
  await tick(100);
  check(2, "B");
  page.rerender(detail());
  await tick();
  expect(times()).toEqual([0, 1000, 1100]);
  expect(times("receipt")).toEqual([0, 1000, 1100]);
  check(4);
  expect(recall(marker)).toBe(original);
});
