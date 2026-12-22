import { currentPairingEpoch } from "@/mobile/pairing-epoch";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import App from "@/mobile/App";
import ArchiveBoard from "@/mobile/ArchiveBoard";

vi.mock("@/mobile/Board", () => ({
  default: ({
    onPaired,
    onHostIdentity,
    onUnpaired,
    onOpenSession,
    onOpenHistory,
  }: {
    onPaired: () => void;
    onHostIdentity: (hostId: string) => void;
    onUnpaired: (epoch: number) => void;
    onOpenSession: (session: { id: string; agentType: string }) => void;
    onOpenHistory: () => void;
  }) => (
    <div>
      <button
        onClick={() => {
          onPaired();
          onHostIdentity("host-route");
        }}
      >
        paired
      </button>
      <button onClick={() => onHostIdentity("other")}>switch host</button>
      <button onClick={() => onUnpaired(currentPairingEpoch())}>unpaired</button>
      <button onClick={() => onOpenSession({ id: "old", agentType: "claude" })}>open detail</button>
      <button onClick={onOpenHistory}>open history</button>
    </div>
  ),
}));
vi.mock("@/mobile/PairPage", () => ({
  default: ({ onPaired }: { onPaired: () => void }) => (
    <button onClick={onPaired}>pair again</button>
  ),
}));
vi.mock("@/mobile/SessionDetail", () => ({ default: () => <div>old detail</div> }));
// ArchiveBoard 通过局部 mock 仅供 App 路由测试；卸载回执测试另用真实组件。
vi.mock("@/mobile/ArchiveBoard", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/mobile/ArchiveBoard")>();
  return {
    ...actual,
    ArchiveWorkspace: () => <div>old history</div>,
    default: vi.fn(actual.default),
  };
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  vi.mocked(ArchiveBoard).mockReset();
});

describe("配对生命周期", () => {
  it.each(["detail", "history"])("重新配对后旧 %s 路由不重挂", async (route) => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => new Response(JSON.stringify({ error: "pairing_invalid" }), { status: 401 }))
    );
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        if (String(input).includes("/m/api/v1/pair/status")) {
          return new Response(null, { status: 404 });
        }
        return new Response(null, { status: 401 });
      })
    );
    render(<App />);
    fireEvent.click(await screen.findByText("paired"));
    fireEvent.click(screen.getByText(route === "detail" ? "open detail" : "open history"));
    expect(screen.getByText(`old ${route}`)).toBeTruthy();
    fireEvent.click(screen.getByText("unpaired"));
    fireEvent.click(await screen.findByText("pair again"));
    expect(screen.queryByText(`old ${route}`)).toBeNull();
  });

  it("历史页卸载后迟到的 403 不触发重新配对", async () => {
    vi.mocked(ArchiveBoard).mockRestore();
    let resolve!: (value: Response) => void;
    const pending = new Promise<Response>((done) => {
      resolve = done;
    });
    vi.stubGlobal(
      "fetch",
      vi.fn(() => pending)
    );
    const unpaired = vi.fn();
    const view = render(
      <ArchiveBoard onBack={vi.fn()} onOpenCard={vi.fn()} onUnpaired={unpaired} />
    );
    expect(vi.mocked(fetch)).toHaveBeenCalled();
    view.unmount();
    await act(async () => {
      resolve(new Response("", { status: 403 }));
    });
    expect(unpaired).not.toHaveBeenCalled();
  });
});

it.each(["unpair", "change host"])(
  "agy_p4_t15 preserves normal reload until %s before opening detail",
  async (mode) => {
    const key = 'tuvis.agy.check.["host-route","s","cli","send"]';
    const pairStatus = vi
      .fn()
      .mockResolvedValueOnce(Response.json({ paired: true, approved: true }))
      .mockResolvedValueOnce(new Response(null, { status: 401 }));
    vi.stubGlobal("fetch", (input: RequestInfo | URL) => {
      if (String(input).includes("/m/api/v1/pair/status")) return pairStatus();
      throw new Error("unexpected fetch: " + String(input));
    });
    sessionStorage.setItem(key, "old");
    render(<App />);
    fireEvent.click(await screen.findByText("paired"));
    expect(sessionStorage.getItem(key)).toBe("old");
    if (mode === "unpair") {
      fireEvent.click(screen.getByText("unpaired"));
      const pairAgain = await screen.findByText("pair again");
      expect(pairStatus).toHaveBeenCalledTimes(2);
      expect(sessionStorage.getItem(key)).toBeNull();
      fireEvent.click(pairAgain);
    } else fireEvent.click(screen.getByText("switch host"));
    expect(sessionStorage.getItem(key)).toBeNull();
  }
);
