import { act, cleanup, fireEvent, render, screen, within, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import App from "@/mobile/App";
import { currentPairingEpoch } from "@/mobile/pairing-epoch";
import i18n from "@/i18n";

type TestSession = {
  id: string;
  agentType: string;
  /** 原生合成行带窗身份；扫描行缺省。 */
  windowIdentity?: string;
  /** 扫描行的进程代际（App 升级判据）。 */
  windowCreationKey?: string;
  pid: number;
};
interface BoardControls {
  onPaired: () => void;
  onHostIdentity: (id: string) => void;
  onOpenSession: (session: TestSession) => void;
  onSessionsChanged: (sessions: TestSession[]) => void;
  onOpenHistory: () => void;
}
interface DetailProps {
  workspaceKey: string;
  onWindowHeaderChange: (value: {
    key: string;
    project: string;
    unknown: boolean;
    status: string;
  }) => void;
  session: TestSession;
  windowDetached: boolean;
  onWindowIdentityChanged: (identity: string) => void;
}
const controls = vi.hoisted(() => ({
  board: {} as BoardControls,
  detail: {} as DetailProps,
  mounts: 0,
  archiveChanged: null as null | ((epoch: number) => void),
}));
vi.mock("@/mobile/Board", () => ({
  default: (props: BoardControls) => {
    controls.board = props;
    return null;
  },
}));
vi.mock("@/mobile/ArchiveDetail", () => ({
  default: (props: {
    onArchiveChanged: (epoch: number) => void;
    hostId: string;
    session: { sessionId: string };
    onBack: () => void;
  }) => {
    controls.archiveChanged = props.onArchiveChanged;
    return (
      <button data-testid="archive-detail" onClick={props.onBack}>
        {props.hostId}:{props.session.sessionId}
      </button>
    );
  },
}));

async function restoreInHistory() {
  const reads = vi.fn();
  vi.stubGlobal("fetch", async (input: RequestInfo | URL) => {
    const url = String(input);
    if (url.includes("/m/api/v1/pair/status")) {
      return Response.json({ paired: true, approved: true, hostId: "fixture-host" });
    }
    if (url.includes("/sessions-archived")) {
      reads();
      return Response.json({
        hostId: "fixture-host",
        archived: [
          {
            agentType: "opencode",
            sessionId: "same",
            projectPath: "/tmp/project",
            projectName: "fixture",
            title: "test",
            lastSeenAt: "2026-11-26T00:00:00Z",
            lastStatus: "idle",
          },
        ],
        projects: ["fixture"],
      });
    }
    if (url.includes("/host"))
      return Response.json({
        host: { hostId: "fixture-host", name: "fixture", platform: "windows", version: "1" },
      });
    throw new Error("unexpected fetch: " + url);
  });
  act(() => controls.board.onOpenHistory());
  fireEvent.click(await screen.findByTestId("archive-card-same"));
  expect(screen.getByTestId("archive-detail")).toHaveTextContent("fixture-host:same");
  act(() => controls.archiveChanged!(currentPairingEpoch()));
  await waitFor(() => expect(reads).toHaveBeenCalledTimes(2));
  expect(screen.getByTestId("archive-detail")).toBeVisible();
}

function exitHistory() {
  fireEvent.click(screen.getByTestId("archive-detail"));
  fireEvent.click(
    within(screen.getByTestId("archive-list-pane")).getByRole("button", {
      name: i18n.t("mobile.archive.backAria"),
    })
  );
  expect(screen.queryByTestId("archive-workspace")).toBeNull();
}
vi.mock("@/mobile/SessionDetail", async () => {
  const React = await import("react");
  function MockDetail(props: DetailProps) {
    controls.detail = props;
    React.useEffect(() => {
      controls.mounts++;
    }, []);
    return (
      <div data-testid="detail">
        {props.session.windowIdentity ?? `scan:${props.session.windowCreationKey}`}:
        {String(props.windowDetached)}
      </div>
    );
  }
  return { default: MockDetail };
});

beforeEach(() => {
  controls.board = {} as BoardControls;
  vi.stubGlobal("fetch", async (input: RequestInfo | URL) => {
    const url = String(input);
    if (url.includes("/m/api/v1/pair/status")) {
      return Response.json({ paired: true, approved: true, hostId: "fixture-host" });
    }
    return Response.json({});
  });
});

afterEach(() => {
  cleanup();
  controls.mounts = 0;
  controls.archiveChanged = null;
  vi.unstubAllGlobals();
});

it("工作区按快照从未知灰灯切到运行黄灯、等待红灯和空闲绿灯", async () => {
  render(<App />);
  await waitFor(() => expect(controls.board.onPaired).toBeTypeOf("function"));
  act(() => {
    controls.board.onPaired();
    controls.board.onHostIdentity("fixture-host");
  });
  const row = {
    id: "agy",
    agentType: "antigravity",
    form: "cli",
    pid: 81,
    status: "processing",
    statusUncertain: true,
  };
  act(() => controls.board.onOpenSession(row));
  const dot = screen.getByTestId("workspace-status-dot");
  expect(dot.className).toContain("--mut");
  for (const [status, color] of [
    ["processing", "yellow"],
    ["waiting", "red"],
    ["idle", "green"],
  ]) {
    const updated = { ...row, status, statusUncertain: false };
    act(() => controls.board.onSessionsChanged([updated]));
    expect(dot.className).toContain(`bg-${color}-500`);
    expect(dot.classList.contains("animate-pulse")).toBe(status === "waiting");
  }
});

it("同 SID 换窗时顶栏只采用目标窗口的目录、PID 和未知状态", async () => {
  render(<App />);
  await waitFor(() => expect(controls.board.onPaired).toBeTypeOf("function"));
  act(() => {
    controls.board.onPaired();
    controls.board.onHostIdentity("fixture-host");
  });
  const row = {
    id: "same",
    agentType: "opencode",
    windowIdentity: "a",
    pid: 81,
    lastActivityAt: "",
  };
  act(() => controls.board.onOpenSession(row));
  expect(
    screen.getByText(i18n.t("mobile.status.windowLabel", { pid: 81 }), { exact: false })
  ).toBeTruthy();
  expect(screen.getByTestId("workspace-status-dot").className).toContain("--mut");
  act(() =>
    controls.detail.onWindowHeaderChange({
      key: controls.detail.workspaceKey,
      project: "project-A",
      unknown: false,
      status: "idle",
    })
  );
  expect(screen.getByText("project-A")).toBeTruthy();
  act(() => controls.board.onOpenSession({ ...row, windowIdentity: "b", pid: 82 }));
  expect(screen.queryByText("project-A")).toBeNull();
  expect(
    screen.getByText(i18n.t("mobile.status.windowLabel", { pid: 82 }), { exact: false })
  ).toBeTruthy();
});

describe("App 扫描行 → 原生行升级", () => {
  it("同 PID 同进程代际的扫描行升级为原生行并清除脱离态", async () => {
    render(<App />);
    await waitFor(() => expect(controls.board.onPaired).toBeTypeOf("function"));
    const scan = {
      id: "same-generation",
      agentType: "opencode",
      windowCreationKey: "133000000000000001",
      pid: 7,
    };
    const native = {
      id: "same-generation",
      agentType: "opencode",
      windowCreationKey: "133000000000000001",
      windowIdentity: "opaque-same-generation",
      pid: 7,
    };
    act(() => {
      controls.board.onPaired();
      controls.board.onHostIdentity("fixture-host");
      controls.board.onOpenSession(scan);
    });
    expect(screen.getByTestId("detail")).toHaveTextContent("scan:133000000000000001:false");
    act(() => controls.board.onSessionsChanged([native]));
    expect(screen.getByTestId("detail")).toHaveTextContent("opaque-same-generation:false");
    // 升级是同一次挂载内的替换（key 变化会重挂；这里只锁身份切换与未进脱离态）
    expect(controls.detail.windowDetached).toBe(false);
  });

  it("同 PID 不同进程代际的扫描行不被新原生行自动升级", async () => {
    render(<App />);
    await waitFor(() => expect(controls.board.onPaired).toBeTypeOf("function"));
    const scan = {
      id: "new-generation",
      agentType: "opencode",
      windowCreationKey: "133000000000000001",
      pid: 8,
    };
    const replacement = {
      id: "new-generation",
      agentType: "opencode",
      windowCreationKey: "133000000000000002",
      windowIdentity: "opaque-new-generation",
      pid: 8,
    };
    act(() => {
      controls.board.onPaired();
      controls.board.onHostIdentity("fixture-host");
      controls.board.onOpenSession(scan);
    });
    expect(screen.getByTestId("detail")).toHaveTextContent("scan:133000000000000001:false");
    act(() => controls.board.onSessionsChanged([replacement]));
    // 旧代际扫描行保留原身份，不静默跳到新代际原生行。
    expect(screen.getByTestId("detail")).toHaveTextContent("scan:133000000000000001:true");
    expect(controls.detail.session.windowIdentity).toBeUndefined();
    expect(screen.getByTestId("detail")).not.toHaveTextContent("opaque-new-generation");
  });
});

it("历史工作区不自动跳转，退出后可显式打开已有缓存中的精确窗口", async () => {
  render(<App />);
  await waitFor(() => expect(controls.board.onPaired).toBeTypeOf("function"));
  const other = { id: "same", agentType: "opencode", windowIdentity: "other", pid: 2 };
  const target = { ...other, windowIdentity: "target", pid: 3 };
  act(() => {
    controls.board.onPaired();
    controls.board.onHostIdentity("fixture-host");
  });
  act(() => controls.board.onSessionsChanged([other, target]));
  await restoreInHistory();
  expect(screen.getByTestId("archive-detail")).toBeInTheDocument();
  expect(screen.queryByTestId("detail")).toBeNull();
  exitHistory();
  act(() => controls.board.onOpenSession(target));
  expect(screen.getByTestId("detail")).toHaveTextContent("target:false");
  expect(controls.detail.session).toEqual(target);
});

it("历史工作区刷新同 SID 多窗时不抢导航，退出后仅进入指定窗口", async () => {
  render(<App />);
  await waitFor(() => expect(controls.board.onPaired).toBeTypeOf("function"));
  const other = { id: "same", agentType: "opencode", windowIdentity: "other", pid: 2 };
  const target = { ...other, windowIdentity: "target", pid: 3 };
  act(() => {
    controls.board.onPaired();
    controls.board.onHostIdentity("fixture-host");
  });
  act(() => controls.board.onSessionsChanged([other, target]));
  await restoreInHistory();
  expect(screen.getByTestId("archive-detail")).toBeInTheDocument();
  act(() => controls.board.onSessionsChanged([other, target]));
  expect(screen.getByTestId("archive-detail")).toBeInTheDocument();
  expect(screen.queryByTestId("detail")).toBeNull();
  exitHistory();
  act(() => controls.board.onOpenSession(target));
  expect(screen.getByTestId("detail")).toHaveTextContent("target:false");
  expect(controls.detail.session).toEqual(target);
  act(() => controls.board.onSessionsChanged([other, target]));
  expect(controls.detail.session).toEqual(target);
});

it("目标窗口尚未出现时不进入同 SID 的兄弟窗口", async () => {
  render(<App />);
  await waitFor(() => expect(controls.board.onPaired).toBeTypeOf("function"));
  const other = { id: "same", agentType: "opencode", windowIdentity: "other", pid: 2 };
  const target = { ...other, windowIdentity: "target", pid: 3 };
  act(() => {
    controls.board.onPaired();
    controls.board.onHostIdentity("fixture-host");
  });
  act(() => controls.board.onSessionsChanged([other]));
  await restoreInHistory();
  expect(screen.queryByTestId("detail")?.textContent ?? "").not.toContain("other");
  act(() => controls.board.onSessionsChanged([other, target]));
  expect(screen.getByTestId("archive-detail")).toBeInTheDocument();
  expect(screen.queryByTestId("detail")).toBeNull();
  exitHistory();
  act(() => controls.board.onOpenSession(target));
  expect(screen.getByTestId("detail")).toHaveTextContent("target:false");
  expect(controls.detail.session).toEqual(target);
});

it("保留脱离窗口的详情，仅在显式重选且精确窗口出现后切换", async () => {
  render(<App />);
  await waitFor(() => expect(controls.board.onPaired).toBeTypeOf("function"));
  const old = { id: "same", agentType: "opencode", windowIdentity: "old", pid: 1 };
  const other = { ...old, windowIdentity: "other", pid: 2 };
  const target = { ...old, windowIdentity: "new", pid: 3 };
  act(() => {
    controls.board.onPaired();
    controls.board.onHostIdentity("fixture-host");
    controls.board.onOpenSession(old);
  });
  expect(screen.getByTestId("detail")).toHaveTextContent("old:false");
  act(() => controls.board.onSessionsChanged([other]));
  expect(screen.getByTestId("detail")).toHaveTextContent("old:true");
  expect(controls.mounts).toBe(1);
  act(() => controls.detail.onWindowIdentityChanged("new"));
  act(() => controls.board.onSessionsChanged([other]));
  expect(screen.getByTestId("detail")).toHaveTextContent("old:true");
  act(() => controls.board.onSessionsChanged([other, target]));
  expect(screen.getByTestId("detail")).toHaveTextContent("new:false");
});
it("窄屏从仅详情切到 Antigravity 时只显示对话栏，失联撤去等待态", async () => {
  vi.stubGlobal("innerWidth", 375);
  render(<App />);
  await waitFor(() => expect(controls.board.onPaired).toBeTypeOf("function"));
  act(() => {
    controls.board.onPaired();
    controls.board.onHostIdentity("fixture-host");
  });
  act(() => controls.board.onOpenSession({ id: "other", agentType: "claude", pid: 42 }));
  fireEvent.click(screen.getByTestId("layout-control"));
  fireEvent.click(screen.getByTestId("layout-option-c"));
  expect(screen.getByTestId("workspace-grid")).toHaveAttribute("data-layout", "c");
  const row = { id: "agy", agentType: "antigravity", form: "cli", pid: 88, status: "waiting" };
  act(() => controls.board.onOpenSession(row));
  expect(screen.getByTestId("workspace-grid")).toHaveAttribute("data-layout", "b");
  expect(screen.getByTestId("workspace-pane-session")).toBeVisible();
  expect(screen.queryByTestId("process-toggle")).toBeNull();
  expect(screen.queryByTestId("waiting-hint")).toBeNull();
  fireEvent.click(screen.getByTestId("layout-control"));
  expect(screen.queryByTestId("layout-option-c")).toBeNull();
  act(() => controls.board.onSessionsChanged([]));
  expect(screen.getByTestId("workspace-status-dot").className).toContain("--mut");
  expect(screen.getByTestId("workspace-status-dot")).not.toHaveClass("animate-pulse");
  expect(controls.detail.windowDetached).toBe(true);
});
