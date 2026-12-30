import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import ArchiveDetail from "@/mobile/ArchiveDetail";
import { currentHostPlatform, fetchHost, pairWithPin, retryRestorePairing } from "@/mobile/api";
import { advancePairingEpoch } from "@/mobile/pairing-epoch";

const card = {
  form: "cli" as const,
  sessionId: "ses_a",
  agentType: "opencode",
  projectPath: "/tmp/project",
  projectName: "project",
  title: "Archive",
  lastStatus: "idle",
  lastSeenAt: new Date().toISOString(),
};
const back = vi.fn();
const detail = (sid = "ses_a", hostId = "host-a", instanceId = "instance-a") => (
  <ArchiveDetail session={{ ...card, sessionId: sid, instanceId }} hostId={hostId} onBack={back} />
);
const open = () => screen.getByTestId("session-open");
const click = async (id = "session-open") => {
  await act(async () => {
    fireEvent.click(screen.getByTestId(id));
  });
  await waitFor(() => expect(open()).not.toBeDisabled());
};
function fixture(mode: string = "pending", platform = "macos") {
  const posts: Record<string, string>[] = [];
  const reads: string[] = [];
  const state = {
    recoverableAttemptId: "",
    mode,
    status: "pending",
    abandon: "pending",
    identity: "window-1",
    wrong: false,
  };
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = new URL(String(input), "http://localhost");
      if (url.pathname.endsWith("/host"))
        return Response.json({ host: { hostId: "host-a", platform } });
      if (url.pathname.endsWith("/session-open/guarded")) {
        const body = JSON.parse(String(init?.body));
        posts.push(body);
        if (body.abandon)
          return Response.json({ status: state.abandon, restoreAttemptId: body.restoreAttemptId });
        if (state.mode === "lost") throw Error("lost");
        if (Number(state.mode))
          return Response.json({ error: "OC_RESTORE_PENDING" }, { status: Number(state.mode) });
        return Response.json({ status: state.mode, restoreAttemptId: body.restoreAttemptId });
      }
      if (url.pathname.endsWith("/session-open/status")) {
        const id = url.searchParams.get("restoreAttemptId")!;
        reads.push(id);
        if (Number(state.status))
          return Response.json(
            {
              error: "not_found",
              restoreAttemptId: state.wrong ? "wrong" : id,
              sessionId: "ses_a",
              expectedHostId: url.searchParams.get("expectedHostId"),
              recoverableAttemptId: state.recoverableAttemptId,
            },
            { status: Number(state.status) }
          );
        return Response.json({
          status: state.status,
          restoreAttemptId: state.wrong ? "different" : id,
          windowIdentity: state.identity,
        });
      }
      return Response.json({ messages: [], hostId: "host-a", ok: true });
    })
  );
  return { state, posts, reads };
}
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  sessionStorage.clear();
  localStorage.clear();
  back.mockClear();
});
it.each(["pending", "lost", "400", "403", "404", "409", "500", "opening"])(
  "F5 后 %s 只查原请求，核实原窗后清锚",
  async (mode) => {
    const { state, posts, reads } = fixture(mode);
    await fetchHost();
    const page = render(detail());
    await click();
    page.unmount();
    const count = reads.length;
    render(detail());
    await click();
    expect(posts).toHaveLength(1);
    expect(reads.slice(count)).toEqual([posts[0].restoreAttemptId]);
    expect(posts[0]).toEqual({
      sessionId: "ses_a",
      agentType: "opencode",
      expectedHostId: "host-a",
      restoreAttemptId: expect.stringMatching(/^[0-9a-f]{32}$/),
      abandon: false,
    });
    state.status = "confirmed";
    fireEvent.click(open());
    await waitFor(() => expect(screen.queryByTestId("session-open-pending-hint")).toBeNull());
    expect(open()).toBeDisabled();
    expect(back).not.toHaveBeenCalled();
    expect(sessionStorage.length).toBe(0);
  }
);

it("主机在飞不清锚，主动结束同号后仅用户再次点击才新开", async () => {
  const { posts, state } = fixture();
  await fetchHost();
  render(detail());
  await click();
  await click("session-abandon");
  expect(sessionStorage.length).toBe(1);
  expect(posts[1]).toEqual({ ...posts[0], abandon: true });
  state.abandon = "abandoned";
  await click("session-abandon");
  expect(posts).toHaveLength(3);
  expect(sessionStorage.length).toBe(0);
  state.status = "confirmed";
  await act(async () => fireEvent.click(open()));
  expect(open()).toBeDisabled();
  expect(posts[3].restoreAttemptId).not.toBe(posts[0].restoreAttemptId);
});
it.each(["404", "403", "500", "bogus"])(
  "查证 %s 时明确两步结束本机核对不会放弃主机",
  async (status) => {
    const { state, posts } = fixture();
    state.status = status;
    await fetchHost();
    render(detail());
    await click();
    expect(screen.queryByTestId("session-abandon")).toBeNull();
    await act(async () => fireEvent.click(screen.getByTestId("restore-forget")));
    expect(open()).toBeDisabled();
    expect(sessionStorage.length).toBe(1);
    await click("restore-forget-confirm");
    expect(sessionStorage.length).toBe(0);
    expect(posts).toHaveLength(1);
    state.status = "confirmed";
    await act(async () => fireEvent.click(open()));
    expect(open()).toBeDisabled();
    expect(posts).toHaveLength(2);
  }
);
it("错号、空白窗口不核销，原号明确未发清锚", async () => {
  const { state, posts } = fixture();
  await fetchHost();
  state.wrong = true;
  state.status = "confirmed";
  render(detail());
  await click();
  state.wrong = false;
  state.identity = "   ";
  await click();
  expect(sessionStorage.length).toBe(1);
  state.status = "not_sent";
  await click();
  expect(sessionStorage.length).toBe(0);
  expect(posts).toHaveLength(1);
});
it("Windows 同号只查状态，不带号放弃", async () => {
  const { posts } = fixture("pending", "windows");
  await fetchHost();
  render(detail());
  await click();
  await click();
  expect(screen.queryByTestId("session-abandon")).toBeNull();
  expect(posts).toHaveLength(1);
});
it("确认前记录被替换时，不清除其他请求或自动提交", async () => {
  const { posts } = fixture("lost");
  await fetchHost();
  render(detail());
  await click();
  const key = sessionStorage.key(0)!;
  fireEvent.click(screen.getByTestId("restore-forget"));
  sessionStorage.setItem(key, "broken");
  await click("restore-forget-confirm");
  expect(sessionStorage.getItem(key)).toBe("broken");
  await click();
  expect(posts).toHaveLength(1);
  fireEvent.click(screen.getByTestId("restore-forget"));
  await click("restore-forget-confirm");
  expect(sessionStorage.getItem(key)).toBeNull();
});
it("无法持久化时不出手，重读也不出手", async () => {
  const { posts } = fixture();
  await fetchHost();
  render(detail());
  const spy = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
    throw Error("quota");
  });
  await click();
  expect(posts).toHaveLength(0);
  spy.mockRestore();
  await click();
  expect(posts).toHaveLength(0);
  await click();
  expect(posts).toHaveLength(1);
});
it("原主机、实例、会话、配对分别隔离", async () => {
  const { posts, reads } = fixture("lost");
  await fetchHost();
  const view = render(detail());
  await click();
  for (const page of [
    detail("ses_b"),
    detail("ses_a", "host-b"),
    detail("ses_a", "host-a", "instance-b"),
  ]) {
    view.rerender(page);
    expect(screen.queryByTestId("restore-forget")).toBeNull();
  }
  view.rerender(detail());
  await click();
  expect(reads).toEqual([posts[0].restoreAttemptId]);
  await act(async () => {
    await pairWithPin("synthetic");
    advancePairingEpoch();
  });
  expect(screen.queryByTestId("restore-forget")).toBeNull();
  expect(posts).toHaveLength(1);
  expect(
    Object.keys(sessionStorage).filter((key) => key.startsWith("tuvis.archive.restore:"))
  ).toHaveLength(1);
});
it("详情切换和重配后忽略迟到的核对，核对期间不能并发放弃", async () => {
  const { posts } = fixture();
  await fetchHost();
  const view = render(detail());
  await click();
  let resolve!: (response: Response) => void;
  vi.mocked(fetch).mockImplementationOnce(
    () =>
      new Promise<Response>((done) => {
        resolve = done;
      })
  );
  fireEvent.click(open());
  expect(open()).toBeDisabled();
  expect(screen.queryByTestId("session-abandon")).toBeNull();
  view.rerender(detail("ses_b"));
  act(() => {
    advancePairingEpoch();
  });
  await act(async () =>
    resolve(
      Response.json({
        status: "confirmed",
        restoreAttemptId: posts[0].restoreAttemptId,
        windowIdentity: "late",
      })
    )
  );
  expect(open()).not.toBeDisabled();
  expect(sessionStorage.length).toBe(1);
  expect(back).not.toHaveBeenCalled();
});
it("复制标签继承原记录，核销时不清同一标签新替换的尝试", async () => {
  const { posts, reads } = fixture();
  await fetchHost();
  const first = render(detail());
  await click();
  first.unmount();
  const key = sessionStorage.key(0)!;
  const previous = sessionStorage.getItem(key)!;
  const second = render(detail());
  await click();
  expect(reads.at(-1)).toBe(posts[0].restoreAttemptId);
  expect(posts).toHaveLength(1);
  const newer = JSON.stringify({ ...JSON.parse(previous), attempt: "a".repeat(32) });
  vi.mocked(fetch).mockImplementationOnce(async () => {
    sessionStorage.setItem(key, newer);
    localStorage.setItem(key, newer);
    return Response.json({
      status: "confirmed",
      restoreAttemptId: posts[0].restoreAttemptId,
      windowIdentity: "previous-window",
    });
  });
  await click();
  expect(sessionStorage.getItem(key)).toBe(newer);
  expect(back).not.toHaveBeenCalled();
  second.unmount();
  render(detail());
  await click();
  expect(reads.at(-1)).toBe("a".repeat(32));
  expect(posts).toHaveLength(1);
});
it("旧标签配对已变化时不能沿旧请求放弃或清锚", async () => {
  const { posts } = fixture();
  await fetchHost();
  render(detail());
  await click();
  const stale = screen.getByTestId("session-abandon");
  await act(async () => {
    await pairWithPin("synthetic");
  });
  expect(screen.queryByTestId("session-abandon")).toBeNull();
  fireEvent.click(stale);
  expect(posts).toHaveLength(1);
  expect(
    Object.keys(sessionStorage).filter((key) => key.startsWith("tuvis.archive.restore:"))
  ).toHaveLength(1);
});
it("主机记录重启后明确 abandoned 才能解锁，下一次主动恢复使用新号", async () => {
  const { state, posts } = fixture("lost");
  await fetchHost();
  const page = render(detail());
  await click();
  page.unmount();
  state.status = "abandoned";
  render(detail());
  await click();
  expect(posts).toHaveLength(1);
  expect(sessionStorage.length).toBe(0);
  await click();
  expect(posts[1].restoreAttemptId).not.toBe(posts[0].restoreAttemptId);
});
it("存储读失败不会开窗，读恢复后先恢复原号", async () => {
  const { posts, reads } = fixture("lost");
  await fetchHost();
  const page = render(detail());
  await click();
  page.unmount();
  const orig = Storage.prototype.getItem;
  const spy = vi.spyOn(Storage.prototype, "getItem").mockImplementation(function (
    this: Storage,
    k: string
  ) {
    if (this === sessionStorage) throw Error("denied");
    return orig.call(this, k);
  });
  render(detail());
  await click();
  expect(posts).toHaveLength(1);
  spy.mockRestore();
  await click();
  await click();
  expect(reads.at(-1)).toBe(posts[0].restoreAttemptId);
  expect(posts).toHaveLength(1);
});
it("核对超时即使传输不理会 abort 也能退出，迟到结果不清锚", async () => {
  const { posts } = fixture("lost");
  await fetchHost();
  render(detail());
  await click();
  let settle!: (response: Response) => void;
  vi.mocked(fetch).mockImplementationOnce(
    () =>
      new Promise<Response>((done) => {
        settle = done;
      })
  );
  vi.useFakeTimers();
  try {
    fireEvent.click(open());
    expect(open()).toBeDisabled();
    await act(async () => vi.advanceTimersByTimeAsync(11000));
    expect(open()).not.toBeDisabled();
    await act(async () =>
      settle(
        Response.json({
          status: "confirmed",
          restoreAttemptId: posts[0].restoreAttemptId,
          windowIdentity: "late",
        })
      )
    );
    expect(sessionStorage.length).toBe(1);
  } finally {
    vi.useRealTimers();
  }
});
it("同源新标签无 sessionStorage 时仅核对原号，主动结束后可发新请求", async () => {
  const { posts, reads, state } = fixture("lost");
  await fetchHost();
  const first = render(detail());
  await click();
  first.unmount();
  sessionStorage.clear();
  render(detail());
  await click();
  expect(posts).toHaveLength(1);
  expect(reads).toEqual([posts[0].restoreAttemptId]);
  expect(sessionStorage.length).toBe(1);
  state.abandon = "abandoned";
  await click("session-abandon");
  expect(sessionStorage.length).toBe(0);
  expect(localStorage.length).toBe(0);
});
it("跨页共享锁写失败不发请求，原页残留可明确退出", async () => {
  const { posts } = fixture();
  await fetchHost();
  render(detail());
  const orig = Storage.prototype.setItem;
  const spy = vi.spyOn(Storage.prototype, "setItem").mockImplementation(function (
    this: Storage,
    k: string,
    v: string
  ) {
    if (this === localStorage) throw Error("quota");
    orig.call(this, k, v);
  });
  await click();
  expect(posts).toHaveLength(0);
  expect(sessionStorage.length).toBe(1);
  spy.mockRestore();
  fireEvent.click(screen.getByTestId("restore-forget"));
  await click("restore-forget-confirm");
  expect(sessionStorage.length).toBe(0);
  expect(posts).toHaveLength(0);
});
it("两处记录冲突时只清本页副本，不覆盖共享尝试", async () => {
  const { posts, reads } = fixture("lost");
  await fetchHost();
  render(detail());
  await click();
  const key = sessionStorage.key(0)!;
  const shared = JSON.stringify({
    ...JSON.parse(sessionStorage.getItem(key)!),
    attempt: "b".repeat(32),
  });
  localStorage.setItem(key, shared);
  await click();
  await click();
  expect(reads).toHaveLength(0);
  fireEvent.click(screen.getByTestId("restore-forget"));
  await click("restore-forget-confirm");
  expect(localStorage.getItem(key)).toBe(shared);
  expect(sessionStorage.length).toBe(0);
  await click();
  expect(reads).toEqual(["b".repeat(32)]);
  expect(posts).toHaveLength(1);
});
it("英文页头的相对时间与结束状态分隔", async () => {
  const { default: i18n } = await import("@/i18n");
  const original = i18n.language;
  try {
    await i18n.changeLanguage("en");
    fixture();
    render(detail());
    expect(await screen.findByText(/(?:ago|now) · Ended/i)).toBeTruthy();
  } finally {
    await i18n.changeLanguage(original);
  }
});
it("共享存储恢复后可主动重读原记录，不借空配对键重开", async () => {
  const { posts, reads } = fixture("lost");
  await fetchHost();
  const page = render(detail());
  await click();
  page.unmount();
  const orig = Storage.prototype.getItem;
  const spy = vi.spyOn(Storage.prototype, "getItem").mockImplementation(function (
    this: Storage,
    k: string
  ) {
    if (this === localStorage) throw Error("denied");
    return orig.call(this, k);
  });
  render(detail());
  await click();
  spy.mockRestore();
  await click();
  await click();
  expect(reads.at(-1)).toBe(posts[0].restoreAttemptId);
  expect(posts).toHaveLength(1);
});

const pairingKey = "tuvis.archive.restore.pairing";
async function failFirstPairMarker() {
  const orig = Storage.prototype.setItem;
  const spy = vi.spyOn(Storage.prototype, "setItem").mockImplementation(function (
    this: Storage,
    k: string,
    v: string
  ) {
    if (this === localStorage && k === pairingKey) throw Error("quota");
    orig.call(this, k, v);
  });
  try {
    await pairWithPin("synthetic");
  } finally {
    spy.mockRestore();
  }
}
it.each(["windows", "other", "500", "missing", "403", "network", "late", "uncached"])(
  "平台变化 %s 同步移除旧主机结束资格",
  async (change) => {
    const { posts } = fixture();
    await fetchHost();
    render(detail());
    await click();
    const stale = screen.getByTestId("session-abandon");
    let resolve!: (response: Response) => void;
    const mac = { host: { hostId: "host-a", platform: "macos" } };
    await act(async () => {
      let slow: Promise<unknown> | undefined;
      if (change === "late") {
        vi.mocked(fetch).mockImplementationOnce(
          () =>
            new Promise<Response>((done) => {
              resolve = done;
            })
        );
        slow = fetchHost();
      }
      vi.mocked(fetch).mockImplementationOnce(async () => {
        if (change === "network") throw Error("offline");
        if (Number(change)) return Response.json(mac, { status: Number(change) });
        return Response.json({
          host: {
            hostId: change === "other" ? "host-b" : "host-a",
            platform: change === "missing" ? undefined : change === "other" ? "macos" : "windows",
          },
        });
      });
      await fetchHost(undefined, { cachePlatform: change !== "uncached" }).catch(() => null);
      if (slow) {
        resolve(Response.json(mac));
        await slow;
      }
    });
    if (change === "uncached") {
      expect(screen.getByTestId("session-abandon")).toBeTruthy();
      return;
    }
    fireEvent.click(stale);
    expect(posts).toHaveLength(1);
    expect(screen.queryByTestId("session-abandon")).toBeNull();
    expect(open()).not.toBeDisabled();
    expect(screen.getByTestId("restore-forget")).toBeTruthy();
  }
);
it("旧主机无号 pending 的协议位只有本页写入时重读可按原协议结束", async () => {
  const { posts } = fixture();
  await fetchHost();
  render(detail());
  const orig = Storage.prototype.setItem;
  const spy = vi.spyOn(Storage.prototype, "setItem").mockImplementation(function (
    this: Storage,
    k: string,
    v: string
  ) {
    if (this === localStorage && v.includes('"legacy":true')) throw Error("quota");
    orig.call(this, k, v);
  });
  vi.mocked(fetch).mockImplementationOnce(async () => Response.json({ status: "pending" }));
  await click();
  spy.mockRestore();
  await act(async () => fireEvent.click(open()));
  vi.mocked(fetch).mockImplementationOnce(async (_, init) => {
    posts.push(JSON.parse(String(init?.body)));
    return Response.json({ status: "abandoned" });
  });
  await click("session-abandon");
  expect(posts[0].abandon).toBe(true);
  expect(posts[0]).not.toHaveProperty("restoreAttemptId");
  expect(sessionStorage.length).toBe(0);
  expect(localStorage.length).toBe(0);
});
it("换配对标记写失败后重读补写，刷新不借旧锚，必须再主动点击", async () => {
  const { posts, reads } = fixture("lost");
  await fetchHost();
  const first = render(detail());
  await click();
  first.unmount();
  await failFirstPairMarker();
  render(detail());
  await click();
  expect(posts).toHaveLength(1);
  expect(reads).toHaveLength(0);
  expect(localStorage.getItem(pairingKey)).toBeTruthy();
  await click();
  expect(posts).toHaveLength(2);
  expect(posts[1].restoreAttemptId).not.toBe(posts[0].restoreAttemptId);
});
it("旧标签未完成配对不得覆盖其他标签新配对", async () => {
  const { posts } = fixture();
  await failFirstPairMarker();
  render(detail());
  // 模拟另一标签真实完成配对，不能只凭一个未知字符串恢复。
  const tab = Object.entries(sessionStorage);
  sessionStorage.clear();
  vi.resetModules();
  const other = await import("@/mobile/api");
  await other.pairWithPin("synthetic");
  const newer = other.restorePairingMarker();
  expect(newer).toBeTruthy();
  sessionStorage.clear();
  for (const [k, v] of tab) sessionStorage.setItem(k, v);
  await click();
  expect(localStorage.getItem(pairingKey)).toBe(newer);
  expect(posts).toHaveLength(0);
  await click();
  expect(posts).toHaveLength(1);
});
it.each([false, true])(
  "配对时共享存储不可读时禁止复用旧记录，重新配对可恢复（本页也不可写 %s）",
  async (tabDenied) => {
    const { posts, reads } = fixture("lost");
    await fetchHost();
    const original = render(detail());
    await click();
    original.unmount();
    const get = vi.spyOn(Storage.prototype, "getItem").mockImplementation(() => {
      throw Error("denied");
    });
    const set = tabDenied
      ? vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
          throw Error("denied");
        })
      : null;
    await pairWithPin("synthetic");
    get.mockRestore();
    set?.mockRestore();
    render(detail());
    await click();
    expect(screen.getByTestId("resume-status")).toHaveTextContent(/重新配对|pair again/i);
    expect(posts).toHaveLength(1);
    expect(reads).toHaveLength(0);
    await act(async () => {
      await pairWithPin("synthetic");
      advancePairingEpoch();
    });
    await click();
    expect(posts).toHaveLength(2);
    expect(reads).toHaveLength(0);
  }
);
it("配对写失败刷新后仍拦截旧标记，完成其他页的新换代后不可覆盖", async () => {
  fixture();
  localStorage.setItem(pairingKey, "old-marker");
  await failFirstPairMarker();
  vi.resetModules();
  const api = await import("@/mobile/api");
  expect(api.restorePairingMarker()).toBeNull();
  api.retryRestorePairing();
  const rotated = api.restorePairingMarker();
  expect(rotated).toBeTruthy();
  expect(rotated).not.toBe("old-marker");
  await api.pairWithPin("synthetic");
  const newer = api.restorePairingMarker();
  expect(newer).not.toBe(rotated);
  retryRestorePairing();
  expect(localStorage.getItem(pairingKey)).toBe(newer);
});

it("配对首次读旧标记失败时共享阻断其他标签与刷新，成功重新配对才解除", async () => {
  fixture();
  vi.resetModules();
  const original = await import("@/mobile/api");
  localStorage.setItem(pairingKey, "old-marker");
  const get = Storage.prototype.getItem;
  let failed = false;
  const spy = vi.spyOn(Storage.prototype, "getItem").mockImplementation(function (
    this: Storage,
    k: string
  ) {
    if (!failed && this === localStorage && k === pairingKey) {
      failed = true;
      throw Error("read unavailable");
    }
    return get.call(this, k);
  });
  await original.pairWithPin("synthetic");
  spy.mockRestore();
  expect(failed).toBe(true);
  expect(original.restorePairingMarker()).toBeNull();
  vi.resetModules();
  const reloaded = await import("@/mobile/api");
  expect(reloaded.restorePairingMarker()).toBeNull();
  sessionStorage.clear();
  vi.resetModules();
  const other = await import("@/mobile/api");
  expect(other.restorePairingMarker()).toBeNull();
  other.retryRestorePairing();
  expect(other.restorePairingMarker()).toBeNull();
  await other.pairWithPin("synthetic");
  const fresh = other.restorePairingMarker();
  expect(fresh).toBeTruthy();
  expect(fresh).not.toBe("old-marker");
  expect(original.restorePairingMarker()).toBe(fresh);
});

it("普通刷新时只有 OpenCode 结束等待失去资格，成功回执后恢复", async () => {
  const { posts } = fixture();
  await fetchHost();
  render(detail());
  await click();
  expect(screen.getByTestId("session-abandon")).toBeTruthy();
  let finish!: (response: Response) => void;
  vi.mocked(fetch).mockImplementationOnce(
    () =>
      new Promise<Response>((done) => {
        finish = done;
      })
  );
  let refresh!: Promise<unknown>;
  act(() => {
    refresh = fetchHost();
  });
  expect(currentHostPlatform("host-a")).toBe("macos");
  expect(screen.queryByTestId("session-abandon")).toBeNull();
  expect(open()).not.toBeDisabled();
  await act(async () => {
    finish(Response.json({ host: { hostId: "host-a", platform: "macos" } }));
    await refresh;
  });
  expect(currentHostPlatform("host-a")).toBe("macos");
  expect(screen.getByTestId("session-abandon")).toBeTruthy();
  expect(posts).toHaveLength(1);
});
it.each([true, false])(
  "换配对后只丢共享存储，刷新不得复用 existing（初读故障 %s）",
  async (fault) => {
    const { posts, reads } = fixture();
    await fetchHost();
    const page = render(detail());
    await click();
    page.unmount();
    const oldKey = sessionStorage.key(0)!;
    const old = sessionStorage.getItem(oldKey);
    expect(oldKey).toContain("existing");
    let failed = false;
    const get = Storage.prototype.getItem;
    const spy = vi.spyOn(Storage.prototype, "getItem").mockImplementation(function (
      this: Storage,
      key: string
    ) {
      if (fault && !failed && this === localStorage && key === pairingKey) {
        failed = true;
        throw Error("unreadable");
      }
      return get.call(this, key);
    });
    await pairWithPin("synthetic");
    spy.mockRestore();
    expect(failed).toBe(fault);
    localStorage.clear();
    vi.resetModules();
    const reloaded = await import("@/mobile/api");
    expect(reloaded.restorePairingMarker()).toBeNull();
    reloaded.retryRestorePairing();
    expect(reloaded.restorePairingMarker()).toBeNull();
    const blocked = render(detail());
    await click();
    blocked.unmount();
    expect(reads).toHaveLength(1);
    expect(posts).toHaveLength(1);
    expect(sessionStorage.getItem(oldKey)).toBe(old);
    // 另一标签使用独立的本页存储，重新配对后恢复原标签副本。
    const tab = Object.entries(sessionStorage);
    sessionStorage.clear();
    vi.resetModules();
    const other = await import("@/mobile/api");
    await other.pairWithPin("synthetic");
    const fresh = other.restorePairingMarker();
    expect(fresh).toBeTruthy();
    expect(fresh).not.toBe("existing");
    sessionStorage.clear();
    for (const [k, v] of tab) sessionStorage.setItem(k, v);
    reloaded.retryRestorePairing();
    expect(reloaded.restorePairingMarker()).toBe(fresh);
    expect(localStorage.getItem(pairingKey)).toBe(fresh);
    render(detail());
    await click();
    expect(posts).toHaveLength(2);
    expect(posts[1].restoreAttemptId).not.toBe(posts[0].restoreAttemptId);
  }
);
it("同页丢失成功标记后不能靠外来字符串恢复，必须再次配对", async () => {
  fixture();
  vi.resetModules();
  const page = await import("@/mobile/api");
  await page.pairWithPin("synthetic");
  const first = page.restorePairingMarker();
  expect(first).toBeTruthy();
  localStorage.removeItem(pairingKey);
  expect(page.restorePairingMarker()).toBeNull();
  localStorage.setItem(pairingKey, "unverified");
  page.retryRestorePairing();
  expect(page.restorePairingMarker()).toBeNull();
  await page.pairWithPin("synthetic");
  const second = page.restorePairingMarker();
  expect(second).toBeTruthy();
  expect(second).not.toBe(first);
  expect(second).not.toBe("unverified");
});
it.each([true, false])(
  "另一标签换配对并丢失共享数据后，原页 existing 孤本不能向主机发包（初读故障 %s）",
  async (fault) => {
    const { posts, reads } = fixture();
    await fetchHost();
    const page = render(detail());
    await click();
    page.unmount();
    const tab = Object.entries(sessionStorage);
    sessionStorage.clear();
    vi.resetModules();
    const other = await import("@/mobile/api");
    const get = Storage.prototype.getItem;
    let failed = false;
    const spy = vi.spyOn(Storage.prototype, "getItem").mockImplementation(function (
      this: Storage,
      key: string
    ) {
      if (fault && !failed && this === localStorage && key === pairingKey) {
        failed = true;
        throw Error("unreadable");
      }
      return get.call(this, key);
    });
    await other.pairWithPin("synthetic");
    spy.mockRestore();
    expect(failed).toBe(fault);
    localStorage.clear();
    sessionStorage.clear();
    for (const [k, v] of tab) sessionStorage.setItem(k, v);
    render(detail());
    await click();
    await click();
    expect(reads).toHaveLength(1);
    expect(posts).toHaveLength(1);
    expect(screen.queryByTestId("session-abandon")).toBeNull();
    fireEvent.click(screen.getByTestId("restore-forget"));
    await click("restore-forget-confirm");
    expect(sessionStorage.length).toBe(0);
    expect(posts).toHaveLength(1);
  }
);
it.each([null, "", "other-marker"])(
  "另一标签重配后共享证明仍在，当前标记异常（%j）时双份 existing 锚不能复活",
  async (marker) => {
    const { posts, reads } = fixture();
    await fetchHost();
    const page = render(detail());
    await click();
    page.unmount();
    const tab = Object.entries(sessionStorage);
    const [key, value] = tab[0];
    expect(key).toContain("existing");
    const shared = localStorage.getItem(key);
    expect(shared).toBeTruthy();
    sessionStorage.clear();
    vi.resetModules();
    const other = await import("@/mobile/api");
    await other.pairWithPin("synthetic");
    const proof = localStorage.getItem(pairingKey + ".confirmed");
    expect(proof).toBeTruthy();
    if (marker === null) localStorage.removeItem(pairingKey);
    else localStorage.setItem(pairingKey, marker);
    sessionStorage.clear();
    for (const [k, v] of tab) sessionStorage.setItem(k, v);
    vi.resetModules();
    const reloaded = await import("@/mobile/api");
    const blocked = render(detail());
    await click();
    blocked.unmount();
    expect(reads).toHaveLength(1);
    expect(posts).toHaveLength(1);
    expect(reloaded.restorePairingMarker()).toBeNull();
    expect(localStorage.getItem(pairingKey + ".confirmed")).toBe(proof);
    expect(localStorage.getItem(key)).toBe(shared);
    expect(sessionStorage.getItem(key)).toBe(value);
    await reloaded.pairWithPin("synthetic");
    expect(reloaded.restorePairingMarker()).toBeTruthy();
    expect(reloaded.restorePairingMarker()).not.toBe(proof);
    render(detail());
    await click();
    expect(posts).toHaveLength(2);
    expect(posts[1].restoreAttemptId).not.toBe(posts[0].restoreAttemptId);
    expect(reads).toEqual(posts.map((post) => post.restoreAttemptId));
  }
);

it("本机退出和刷新后只读找回主机原号，明确结束后才能再开", async () => {
  const { posts, reads, state } = fixture();
  await fetchHost();
  const view = render(detail());
  await click();
  const a = posts[0].restoreAttemptId;
  fireEvent.click(screen.getByTestId("restore-forget"));
  await click("restore-forget-confirm");
  view.unmount();
  render(detail());
  state.mode = "409";
  await click();
  const b = posts[1].restoreAttemptId;
  expect(b).not.toBe(a);
  state.status = "404";
  state.recoverableAttemptId = a;
  state.wrong = true;
  await click();
  expect(screen.queryByTestId("restore-recover")).toBeNull();
  state.wrong = false;
  await click();
  expect(reads.at(-1)).toBe(b);
  expect(screen.queryByTestId("session-abandon")).toBeNull();
  state.status = "403";
  await click("restore-recover");
  expect(reads.at(-1)).toBe(a);
  expect(posts).toHaveLength(2);
  expect(screen.queryByTestId("session-abandon")).toBeNull();
  state.status = "pending";
  await click();
  state.abandon = "abandoned";
  await click("session-abandon");
  expect(posts[2]).toEqual({ ...posts[0], abandon: true });
  expect(sessionStorage.length).toBe(0);
  state.mode = "pending";
  await click();
  expect(posts).toHaveLength(4);
  expect([a, b]).not.toContain(posts[3].restoreAttemptId);
});
it("找回原号前换配对，旧入口不可复用", async () => {
  const { posts, reads, state } = fixture("409");
  await fetchHost();
  render(detail());
  await click();
  state.status = "404";
  state.recoverableAttemptId = "d".repeat(32);
  await click();
  expect(screen.getByTestId("restore-recover")).toBeInTheDocument();
  act(() => advancePairingEpoch());
  expect(screen.queryByTestId("restore-recover")).toBeNull();
  expect(reads).toHaveLength(1);
  expect(posts).toHaveLength(1);
});
