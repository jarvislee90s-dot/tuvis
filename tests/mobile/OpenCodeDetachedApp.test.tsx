import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import App from "@/mobile/App";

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
  onOpenSession: (session: TestSession) => void;
  onSessionsChanged: (sessions: TestSession[]) => void;
  onOpenHistory: () => void;
}
interface DetailProps {
  session: TestSession;
  windowDetached: boolean;
  onWindowIdentityChanged: (identity: string) => void;
}
const controls = vi.hoisted(() => ({
  board: {} as BoardControls,
  detail: {} as DetailProps,
  mounts: 0,
  openArchive: null as null | ((session: unknown) => void),
  activated: null as null | ((target?: { sessionId: string; windowIdentity: string }) => void),
}));
vi.mock("@/mobile/Board", () => ({
  default: (props: BoardControls) => {
    controls.board = props;
    return null;
  },
}));
vi.mock("@/mobile/ArchiveBoard", () => ({
  default: (props: { onOpenCard: (session: unknown) => void }) => {
    controls.openArchive = props.onOpenCard;
    return null;
  },
}));
vi.mock("@/mobile/ArchiveDetail", () => ({
  default: (props: {
    onActivated: (target?: { sessionId: string; windowIdentity: string }) => void;
  }) => {
    controls.activated = props.onActivated;
    return <div data-testid="archive-detail" />;
  },
}));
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

afterEach(() => {
  cleanup();
  controls.mounts = 0;
  controls.openArchive = null;
  controls.activated = null;
});

describe("App 扫描行 → 原生行升级", () => {
  it("同 PID 同进程代际的扫描行升级为原生行并清除脱离态", () => {
    render(<App />);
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
      controls.board.onOpenSession(scan);
    });
    expect(screen.getByTestId("detail")).toHaveTextContent("scan:133000000000000001:false");
    act(() => controls.board.onSessionsChanged([native]));
    expect(screen.getByTestId("detail")).toHaveTextContent("opaque-same-generation:false");
    // 升级是同一次挂载内的替换（key 变化会重挂；这里只锁身份切换与未进脱离态）
    expect(controls.detail.windowDetached).toBe(false);
  });

  it("同 PID 不同进程代际的扫描行不被新原生行自动升级", () => {
    render(<App />);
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

it("归档恢复确认立即命中已有缓存中的精确窗口", () => {
  render(<App />);
  const other = { id: "same", agentType: "opencode", windowIdentity: "other", pid: 2 };
  const target = { ...other, windowIdentity: "target", pid: 3 };
  act(() => controls.board.onPaired());
  act(() => controls.board.onSessionsChanged([other, target]));
  act(() => controls.board.onOpenHistory());
  act(() => controls.openArchive!({ sessionId: "same", agentType: "opencode" }));
  act(() => controls.activated!({ sessionId: "same", windowIdentity: "target" }));
  expect(screen.getByTestId("detail")).toHaveTextContent("target:false");
  expect(controls.detail.session).toEqual(target);
});

it("归档恢复确认只进入同 SID 的目标窗口详情", () => {
  render(<App />);
  const other = { id: "same", agentType: "opencode", windowIdentity: "other", pid: 2 };
  const target = { ...other, windowIdentity: "target", pid: 3 };
  act(() => controls.board.onPaired());
  act(() => controls.board.onSessionsChanged([other, target]));
  act(() => controls.board.onOpenHistory());
  act(() => controls.openArchive!({ sessionId: "same", agentType: "opencode" }));
  expect(screen.getByTestId("archive-detail")).toBeInTheDocument();
  act(() => controls.activated!({ sessionId: "same", windowIdentity: "target" }));
  act(() => controls.board.onSessionsChanged([other, target]));
  expect(screen.getByTestId("detail")).toHaveTextContent("target:false");
  expect(controls.detail.session).toEqual(target);
  act(() => controls.board.onSessionsChanged([other, target]));
  expect(controls.detail.session).toEqual(target);
});

it("目标窗口尚未出现时不进入同 SID 的兄弟窗口", () => {
  render(<App />);
  const other = { id: "same", agentType: "opencode", windowIdentity: "other", pid: 2 };
  const target = { ...other, windowIdentity: "target", pid: 3 };
  act(() => controls.board.onPaired());
  act(() => controls.board.onSessionsChanged([other]));
  act(() => controls.board.onOpenHistory());
  act(() => controls.openArchive!({ sessionId: "same", agentType: "opencode" }));
  act(() => controls.activated!({ sessionId: "same", windowIdentity: "target" }));
  expect(screen.queryByTestId("detail")?.textContent ?? "").not.toContain("other");
  act(() => controls.board.onSessionsChanged([other, target]));
  expect(screen.getByTestId("detail")).toHaveTextContent("target:false");
  expect(controls.detail.session).toEqual(target);
});

it("保留脱离窗口的详情，仅在显式重选且精确窗口出现后切换", () => {
  render(<App />);
  const old = { id: "same", agentType: "opencode", windowIdentity: "old", pid: 1 };
  const other = { ...old, windowIdentity: "other", pid: 2 };
  const target = { ...old, windowIdentity: "new", pid: 3 };
  act(() => {
    controls.board.onPaired();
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
