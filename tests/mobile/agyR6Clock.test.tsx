import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import Composer from "@/mobile/antigravity/Composer";
import { clearAgyMarkers, prefix } from "@/mobile/antigravity/markers";
import { clearDrafts } from "@/mobile/antigravity/drafts";
import i18n from "@/i18n";

beforeEach(async () => {
  await i18n.changeLanguage("zh");
  vi.useFakeTimers();
});
afterEach(() => {
  cleanup();
  clearAgyMarkers();
  clearDrafts();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

const key = prefix + JSON.stringify(["host", "A", "cli", "send", "v"]);
const editor = (active = true) => (
  <Composer
    view={{
      hostId: "host",
      sessionId: "A",
      form: "cli",
      viewId: "v",
      binding: "s-ticket",
      allowed: ["send"],
      phase: "idle",
    }}
    active={active}
    reader={{ draftScope: "a".repeat(64), recheck: vi.fn() }}
    refresh={vi.fn()}
  />
);
function reply(actionId: string, state: string, manualConfirmed = false) {
  return Response.json({ hostId: "host", sessionId: "A", actionId, state, manualConfirmed });
}
function network(read: (id: string, ms: number) => Response | Promise<Response>) {
  const start = Date.now();
  const posts: string[] = [],
    checks: number[] = [],
    ids: string[] = [],
    confirmations: string[] = [];
  vi.stubGlobal("fetch", async (path: string, init?: RequestInit) => {
    const url = new URL(path, location.origin);
    if (url.pathname.endsWith("/receipt")) {
      const id = url.searchParams.get("action_id")!;
      ids.push(id);
      checks.push(Date.now() - start);
      return read(id, Date.now() - start);
    }
    const { actionId } = JSON.parse(String(init?.body));
    if (url.pathname.endsWith("/confirm")) {
      confirmations.push(actionId);
      return reply(actionId, "observed", true);
    }
    posts.push(actionId);
    return reply(actionId, "checking");
  });
  return { posts, checks, ids, confirmations };
}
async function tick(ms = 0) {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(ms);
  });
}
async function send() {
  const page = render(editor());
  fireEvent.change(screen.getByRole("textbox"), { target: { value: "hello" } });
  fireEvent.click(screen.getByRole("button", { name: "发送" }));
  await tick();
  return page;
}
it.each([
  [3, 3],
  [10, 11],
  [16, 19],
  [25, 29],
])("agy_r6_t12_03_clock input at %i seconds observed at %i", async (at, found) => {
  const { posts, checks, ids } = network((id, ms) =>
    reply(id, ms >= at * 1000 ? "observed" : ms >= 15000 ? "unknown" : "checking")
  );
  await send();
  await tick(found * 1000 - 1);
  expect(screen.queryByTestId("agy-confirm-observed")).toBeNull();
  await tick(1);
  expect(screen.getByTestId("agy-confirm-observed")).toBeEnabled();
  await tick(150000);
  expect(checks.at(-1)).toBe(found * 1000);
  expect(posts).toHaveLength(1);
  expect(new Set(ids)).toEqual(new Set(posts));
});

it("agy_r6_t12_03_clock focus checks observed once, 503 and stale checking do not erase it", async () => {
  const { checks, posts, confirmations } = network((id, ms) =>
    ms === 7000
      ? new Response(null, { status: 503 })
      : reply(id, ms === 6000 ? "observed" : "checking")
  );
  await send();
  await tick(7000);
  expect(checks).toEqual([1000, 3000, 6000]);
  expect(screen.getByTestId("agy-confirm-observed")).toBeEnabled();
  fireEvent.blur(window);
  fireEvent.focus(window);
  await tick();
  expect(checks).toEqual([1000, 3000, 6000, 7000]);
  expect(screen.getByTestId("agy-confirm-observed")).toBeEnabled();
  await tick(1000);
  fireEvent.online(window);
  await tick();
  expect(screen.getByTestId("agy-confirm-observed")).toBeEnabled();
  fireEvent.click(screen.getByTestId("agy-confirm-observed"));
  await tick(150000);
  expect(confirmations).toEqual(posts);
  expect(posts).toHaveLength(1);
  expect(checks).toEqual([1000, 3000, 6000, 7000, 8000]);
  expect(sessionStorage.getItem(key)).toBeNull();
});

it("agy_r6_t12_03_clock activation after 120s keeps the original slow clock", async () => {
  const { checks } = network((id) => reply(id, "checking"));
  const page = await send();
  await tick(119000);
  expect(checks.slice(-2)).toEqual([109000, 119000]);
  page.rerender(editor(false));
  await tick(2000);
  page.rerender(editor());
  await tick(14999);
  expect(checks.at(-1)).toBe(121000);
  await tick(1);
  expect(checks.at(-1)).toBe(136000);
});

it("agy_r6_t12_03_clock repeated recovery events share one read even across concurrent editors", async () => {
  sessionStorage.setItem(key, "existing");
  let release!: (value: Response) => void;
  const { checks, posts } = network(
    () =>
      new Promise((resolve) => {
        release = resolve;
      })
  );
  render(editor());
  render(editor());
  fireEvent.focus(window);
  fireEvent.online(window);
  fireEvent(document, new Event("visibilitychange"));
  await tick(4000);
  expect(checks).toEqual([0]);
  release(reply("existing", "observed"));
  await tick();
  expect(checks).toEqual([0]);
  expect(
    screen
      .getAllByTestId("agy-confirm-observed")
      .every((button) => !button.hasAttribute("disabled"))
  ).toBe(true);
  expect(posts).toHaveLength(0);
});

it("agy_r6_t12_05_late storage-only marker with no registration keeps the new draft and polls only its ID", async () => {
  sessionStorage.setItem(key, "original");
  const { checks, posts, ids, confirmations } = network(() => new Response(null, { status: 404 }));
  render(editor());
  await tick();
  fireEvent.change(screen.getByRole("textbox"), { target: { value: "new draft" } });
  await tick(14999);
  expect(checks).toEqual([0]);
  await tick(1);
  expect(ids).toEqual(["original", "original"]);
  expect(screen.getByTestId("agy-confirm-not-observed")).toBeDisabled();
  expect(screen.getByRole("textbox")).toHaveValue("new draft");
  expect(sessionStorage.getItem(key)).toBe("original");
  expect([...posts, ...confirmations]).toEqual([]);
});

it("agy_r6_t12_05_late 404 remains read-only when returning to the card during a 503", async () => {
  sessionStorage.setItem(key, "missing");
  const { posts, confirmations, ids } = network(
    (_id, ms) => new Response(null, { status: ms === 0 ? 404 : 503 })
  );
  const page = render(editor());
  await tick(1000);
  expect(screen.getByTestId("agy-confirm-not-observed")).toBeDisabled();
  page.unmount();
  render(editor());
  await tick();
  expect(screen.getByTestId("agy-confirm-not-observed")).toBeDisabled();
  await tick(15000);
  expect(ids).toEqual(["missing", "missing", "missing"]);
  expect([...posts, ...confirmations]).toEqual([]);
});

it("agy_r6_t12_03_clock hidden cancels read and visible recovery ignores the aborted result", async () => {
  let hidden = false;
  vi.spyOn(document, "hidden", "get").mockImplementation(() => hidden);
  let release!: (response: Response) => void;
  const { posts, checks } = network((id, ms) =>
    ms === 1000
      ? new Promise((resolve) => {
          release = resolve;
        })
      : reply(id, "observed")
  );
  await send();
  await tick(1000);
  hidden = true;
  fireEvent(document, new Event("visibilitychange"));
  await tick(3000);
  hidden = false;
  fireEvent(document, new Event("visibilitychange"));
  fireEvent.focus(window);
  await tick();
  expect(checks).toEqual([1000, 4000]);
  release(reply(posts[0], "applied"));
  await tick();
  expect(screen.getByTestId("agy-confirm-observed")).toBeEnabled();
  expect(sessionStorage.getItem(key)).toBe(posts[0]);
  expect(screen.getByRole("textbox")).toHaveValue("hello");
});

it("agy_r6_t12_03_clock a manual read reaching observed retires the older timer", async () => {
  const { checks } = network((id) => reply(id, "observed"));
  await send();
  await tick(500);
  fireEvent.click(screen.getByRole("button", { name: "核对送达" }));
  await tick(20000);
  expect(checks).toEqual([500]);
  expect(screen.getByTestId("agy-confirm-observed")).toBeEnabled();
});

it("agy_r6_t12_05_late confirm conflict followed by 503 permits only original ID reads until verified", async () => {
  sessionStorage.setItem(key, "original");
  const { ids, posts } = network((id, ms) =>
    ms === 0 ? reply(id, "unknown") : new Response(null, { status: 503 })
  );
  const original = globalThis.fetch;
  let confirms = 0;
  vi.stubGlobal("fetch", async (path: string, init?: RequestInit) => {
    if (path.endsWith("/confirm")) {
      confirms++;
      return new Response(null, { status: 409 });
    }
    return original(path, init);
  });
  render(editor());
  await tick(100);
  fireEvent.click(screen.getByTestId("agy-confirm-not-observed"));
  await tick();
  expect(ids).toEqual(["original", "original"]);
  expect(screen.getByTestId("agy-confirm-not-observed")).toBeDisabled();
  await tick(14999);
  expect(ids).toHaveLength(2);
  await tick(1);
  expect(ids).toEqual(["original", "original", "original"]);
  expect(confirms).toBe(1);
  expect(posts).toHaveLength(0);
});

it("agy_r6_t12_03_clock delayed transport cannot keep a timed-out read locked or overwrite recovery", async () => {
  let release!: (response: Response) => void;
  const { posts, checks } = network((id, ms) =>
    ms === 1000
      ? new Promise((resolve) => {
          release = resolve;
        })
      : reply(id, "observed")
  );
  await send();
  await tick(18000);
  expect(checks).toEqual([1000, 18000]);
  release(reply(posts[0], "applied"));
  await tick(50000);
  expect(screen.getByTestId("agy-confirm-observed")).toBeEnabled();
  expect(sessionStorage.getItem(key)).toBe(posts[0]);
  expect(checks).toEqual([1000, 18000]);
});

it("agy_r6_t12_05_late lost manual response settles via GET while preserving a new revision", async () => {
  let confirmed = false;
  const { posts, ids } = network((id) => reply(id, "observed", confirmed));
  const original = globalThis.fetch;
  vi.stubGlobal("fetch", async (path: string, init?: RequestInit) => {
    if (path.endsWith("/confirm")) {
      confirmed = true;
      throw new TypeError("lost");
    }
    return original(path, init);
  });
  await send();
  await tick(1000);
  fireEvent.change(screen.getByRole("textbox"), { target: { value: "next" } });
  fireEvent.click(screen.getByTestId("agy-confirm-observed"));
  await tick(10000);
  expect(sessionStorage.getItem(key)).toBeNull();
  expect(screen.getByRole("textbox")).toHaveValue("next");
  expect(posts).toHaveLength(1);
  expect(ids).toEqual([posts[0], posts[0]]);
});

it("agy_r6_t12_03_clock unmount clears the deadline even if transport ignores abort", async () => {
  sessionStorage.setItem(key, "old");
  const { checks } = network(() => new Promise<Response>(() => {}));
  const before = vi.getTimerCount();
  const page = render(editor());
  await tick();
  expect(checks).toEqual([0]);
  page.unmount();
  expect(vi.getTimerCount()).toBe(before);
});

it.each(["503", "timeout"])(
  "agy_r6_t12_fix1 cold ID after 404 and %s stays read-only until verified",
  async (mode) => {
    sessionStorage.setItem(key, "cold");
    let stage = 0;
    const { posts, confirmations } = network((id) => {
      if (!stage) return new Response(null, { status: 404 });
      if (stage === 1)
        return mode === "503"
          ? new Response(null, { status: 503 })
          : new Promise<Response>(() => {});
      return reply(id, "unknown");
    });
    const page = render(editor());
    await tick();
    expect(screen.getByTestId("agy-action-not-found")).toBeVisible();
    page.unmount();
    const id = sessionStorage.getItem(key)!;
    clearAgyMarkers();
    sessionStorage.setItem(key, id);
    stage++;
    render(editor());
    await tick(mode === "503" ? 0 : 15000);
    const button = screen.getByTestId("agy-confirm-not-observed");
    expect(button).toBeDisabled();
    fireEvent.click(button);
    expect([...posts, ...confirmations]).toEqual([]);
    expect(screen.queryByTestId("agy-action-not-found")).toBeNull();
    stage++;
    fireEvent.online(window);
    await tick();
    expect(screen.getByTestId("agy-confirm-not-observed")).toBeEnabled();
  }
);

it("agy_r6_t12_fix1 only an owned explicit conflict supersedes observation and survives remount", async () => {
  sessionStorage.setItem(key, "one");
  let stage = 0;
  const { confirmations } = network((id) => {
    if (!stage || stage === 4) return reply(id, "observed");
    if (stage === 1) return reply(id, "unknown");
    return Response.json({
      hostId: "host",
      sessionId: "A",
      actionId: stage === 2 ? "other" : id,
      state: "unknown",
      reasonCode: "evidence_conflict",
    });
  });
  const page = render(editor());
  await tick();
  const old = screen.getByTestId("agy-confirm-observed");
  for (stage = 1; stage <= 3; stage++) {
    fireEvent.focus(window);
    await tick();
    if (stage < 3) expect(old).toBeEnabled();
  }
  expect(screen.queryByTestId("agy-confirm-observed")).toBeNull();
  fireEvent.click(old);
  expect(confirmations).toEqual([]);
  page.unmount();
  render(editor());
  await tick();
  expect(screen.getByTestId("agy-confirm-not-observed")).toBeEnabled();
  expect(sessionStorage.getItem(key)).toBe("one");
});

it("agy_r6_t12_fix1 shared 404 after registration is a ledger error and locks both editors", async () => {
  sessionStorage.setItem(key, "one");
  let missing = false;
  const { confirmations } = network((id) =>
    missing ? new Response(null, { status: 404 }) : reply(id, "observed")
  );
  render(editor());
  render(editor());
  await tick();
  missing = true;
  fireEvent.click(screen.getAllByRole("button", { name: "核对送达" })[0]);
  await tick();
  const notices = screen.getAllByTestId("agy-action-not-found");
  expect(notices).toHaveLength(2);
  for (const notice of notices) expect(notice).toHaveTextContent("已登记");
  for (const button of screen.getAllByTestId("agy-confirm-observed")) expect(button).toBeDisabled();
  expect(confirmations).toEqual([]);
});

it("agy_r6_t12_fix1 shared settlement retires both A buttons and never confirms B from A", async () => {
  sessionStorage.setItem(key, "one");
  const { confirmations, posts } = network((id) => reply(id, "observed"));
  render(editor());
  render(editor());
  await tick();
  const [first, old] = screen.getAllByTestId("agy-confirm-observed");
  fireEvent.click(first);
  await tick();
  expect.soft(screen.queryByTestId("agy-confirm-observed")).toBeNull();
  fireEvent.change(screen.getAllByRole("textbox")[0], { target: { value: "new" } });
  fireEvent.click(screen.getAllByRole("button", { name: "发送" })[0]);
  await tick();
  expect(posts).toHaveLength(1);
  fireEvent.click(old);
  await tick();
  expect(confirmations).toEqual(["one"]);
  expect(sessionStorage.getItem(key)).toBe(posts[0]);
});

it("agy_r6_t12_fix1 later conflict blocks an in-flight observed confirmation across editors", async () => {
  sessionStorage.setItem(key, "one");
  let conflict = false;
  const { posts } = network((id) =>
    conflict
      ? Response.json({
          hostId: "host",
          sessionId: "A",
          actionId: id,
          state: "unknown",
          reasonCode: "evidence_conflict",
        })
      : reply(id, "observed")
  );
  const original = globalThis.fetch;
  let release!: (value: Response) => void;
  vi.stubGlobal("fetch", async (path: string, init?: RequestInit) => {
    if (path.endsWith("/confirm"))
      return new Promise<Response>((resolve) => {
        release = resolve;
      });
    return original(path, init);
  });
  render(editor());
  render(editor());
  await tick();
  fireEvent.click(screen.getAllByTestId("agy-confirm-observed")[0]);
  conflict = true;
  fireEvent.click(screen.getAllByRole("button", { name: "核对送达" })[1]);
  await tick();
  expect(screen.queryByTestId("agy-confirm-observed")).toBeNull();
  release(reply("one", "observed", true));
  await tick();
  expect(sessionStorage.getItem(key)).toBe("one");
  expect(screen.getAllByTestId("agy-confirm-not-observed")).toHaveLength(2);
  expect(posts).toEqual([]);
});

it.each([404, 409])(
  "agy_r6_t12_fix1 confirm %i only releases a verified original notSent",
  async (status) => {
    sessionStorage.setItem(key, "pending");
    let read = 0;
    const { posts } = network((id) =>
      ++read === 1 ? reply(id, "unknown") : reply(read === 2 ? "wrong" : id, "notSent")
    );
    const original = globalThis.fetch;
    vi.stubGlobal("fetch", async (path: string, init?: RequestInit) => {
      if (path.endsWith("/confirm")) return new Response(null, { status });
      return original(path, init);
    });
    render(editor());
    await tick();
    fireEvent.change(screen.getByRole("textbox"), { target: { value: "preserve" } });
    fireEvent.click(screen.getByTestId("agy-confirm-not-observed"));
    await tick();
    expect(sessionStorage.getItem(key)).toBe("pending");
    expect(screen.getByTestId("agy-confirm-not-observed")).toBeDisabled();
    fireEvent.click(screen.getByRole("button", { name: "核对送达" }));
    await tick();
    expect(sessionStorage.getItem(key)).toBeNull();
    expect(screen.getByRole("button", { name: "准备重试" })).toBeEnabled();
    expect(screen.getByRole("textbox")).toHaveValue("preserve");
    expect(posts).toEqual([]);
  }
);
