import { afterEach, describe, expect, it, vi } from "vitest";
import { connectEvents, fetchSessions } from "@/mobile/api";
import { applyTransition, filterBoardSessions } from "@/mobile/board-logic";
import type { Session, SessionsResponse, TransitionEvent } from "@/types/session";
import { MockEventSource } from "./eventSourceMock";

const a = "133500000000000000";
const b = "133500000000000001";

// 原始 wire JSON 保留数字字面量，避免测试夹具在序列化前就丢失精度。
function sessionJson(fields: string): string {
  return `{"id":"s1","agentType":"opencode","pid":42,"status":"processing","projectName":"p","projectPath":"/p","title":null,"gitBranch":null,"githubUrl":null,"lastMessage":null,"lastMessageRole":null,"lastMessageSubagentReport":false,"flapFromSubagentActivity":false,"lastActivityAt":"","cpuUsage":0,"activeSubagentCount":0,"form":"cli","jumpSupported":false,"unread":false,${fields}}`;
}
function snapshotJson(...sessions: string[]): string {
  return `{"sessions":[${sessions.join(",")}],"totalCount":${sessions.length},"waitingCount":0}`;
}
function eventJson(fields: string): string {
  return `{"sessionId":"s1","agentType":"opencode","pid":42,"from":"processing","to":"waiting","projectName":"p","lastMessage":"done","flapFromSubagentActivity":false,"ts":42,${fields}}`;
}
function session(fields: string): Session {
  return JSON.parse(sessionJson(fields)) as Session;
}
function event(fields: string): TransitionEvent {
  return JSON.parse(eventJson(fields)) as TransitionEvent;
}

afterEach(() => {
  vi.unstubAllGlobals();
  MockEventSource.reset();
});

describe("Windows FILETIME 字符串代际", () => {
  it("GET 原始 JSON 中相邻刻度的裸行不会被原生窗口去重", async () => {
    const raw = snapshotJson(
      sessionJson(`"windowIdentity":"win-a","windowCreation":${a},"windowCreationKey":"${a}"`),
      sessionJson(`"windowCreation":${b},"windowCreationKey":"${b}"`)
    );
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => new Response(raw))
    );
    const payload = await fetchSessions<SessionsResponse>();
    expect(payload).not.toBeNull();
    expect(filterBoardSessions(payload!.sessions)).toHaveLength(2);
    expect(payload!.sessions[0].windowIdentity).toBe("win-a");
  });

  it("SSE 原始 JSON 的相邻刻度只更新对应代际", () => {
    vi.stubGlobal("EventSource", MockEventSource);
    const onSnapshot = vi.fn();
    const onTransition = vi.fn();
    const stop = connectEvents(onSnapshot, onTransition, vi.fn());
    MockEventSource.latest().emit(
      "snapshot",
      snapshotJson(
        sessionJson(`"windowCreation":${a},"windowCreationKey":"${a}"`),
        sessionJson(`"windowCreation":${b},"windowCreationKey":"${b}"`)
      )
    );
    MockEventSource.latest().emit(
      "transition",
      eventJson(`"windowCreation":${b},"windowCreationKey":"${b}"`)
    );
    expect(onSnapshot).toHaveBeenCalledOnce();
    expect(onTransition).toHaveBeenCalledOnce();
    const rows = (onSnapshot.mock.calls[0][0] as SessionsResponse).sessions;
    const out = applyTransition(rows, onTransition.mock.calls[0][0] as TransitionEvent);
    expect(out[0]).toBe(rows[0]);
    expect(out[1].status).toBe("waiting");
    stop();
  });

  it("新字符串相同时优先于不一致的旧数字进行去重", () => {
    const native = session(
      `"windowIdentity":"win-a","windowCreation":100,"windowCreationKey":"${a}"`
    );
    const naked = session(`"windowCreation":200,"windowCreationKey":"${a}"`);
    expect(filterBoardSessions([native, naked])).toEqual([native]);
  });

  it("新字符串不同时优先于相同的旧数字阻止跃迁匹配", () => {
    const row = session(`"windowCreation":100,"windowCreationKey":"${a}"`);
    expect(
      applyTransition([row], event(`"windowCreation":100,"windowCreationKey":"${b}"`))[0]
    ).toBe(row);
  });

  it("旧安全整数仍可用于同代际去重", () => {
    const native = session('"windowIdentity":"win-a","windowCreation":9007199254740991');
    const naked = session('"windowCreation":9007199254740991');
    expect(filterBoardSessions([native, naked])).toEqual([native]);
  });

  it("旧安全整数仍可用于跃迁匹配", () => {
    const row = session('"windowCreation":9007199254740991');
    expect(applyTransition([row], event('"windowCreation":9007199254740991'))[0].status).toBe(
      "waiting"
    );
  });

  it("不安全旧数字不能证明去重代际相同", () => {
    const native = session(`"windowIdentity":"win-a","windowCreation":${a}`);
    const naked = session(`"windowCreation":${b}`);
    expect(filterBoardSessions([native, naked])).toEqual([native, naked]);
  });

  it("不安全旧数字不能证明跃迁代际相同", () => {
    const row = session(`"windowCreation":${a}`);
    expect(applyTransition([row], event(`"windowCreation":${b}`))[0]).toBe(row);
  });

  it("原生窗口身份不被裸跃迁改写", () => {
    const native = session(
      `"windowIdentity":"opaque-window-id","windowCreation":${a},"windowCreationKey":"${a}"`
    );
    const out = applyTransition(
      [native],
      event(`"windowCreation":${a},"windowCreationKey":"${a}"`)
    );
    expect(out[0]).toBe(native);
    expect(out[0].windowIdentity).toBe("opaque-window-id");
  });
});
