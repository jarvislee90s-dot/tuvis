import AntigravityDetail from "@/mobile/AntigravityDetail";
import { prefix, remember } from "@/mobile/antigravity/markers";
import type { Session } from "@/types/session";

export const marker = prefix + JSON.stringify(["host", "A", "cli", "send", "original-view"]);
export const original = "original-action";
export function detail(id = "A") {
  const session = {
    id,
    agentType: "antigravity",
    form: "cli",
    status: "idle",
    title: id,
    projectPath: "/tmp",
    pid: 17,
  } as Session;
  return <AntigravityDetail session={session} onBack={() => {}} expectedHostId="host" />;
}
export function body(count: number, id = "A") {
  return Response.json({
    hostId: "host",
    antigravity: {
      sessionId: id,
      form: "cli",
      reason: "recorded",
      capabilities: { read: true },
      draftScope: "a".repeat(64),
    },
    truncated: false,
    messages: Array.from({ length: count }, (_, index) => {
      const role = index % 2 ? "assistant" : "user";
      return {
        seq: index + 1,
        kind: role,
        role,
        content: id + "-" + role + "-" + (index + 1),
        ts: null,
      };
    }),
  });
}
export function receipt(state: string, actionId = original) {
  return Response.json({ hostId: "host", sessionId: "A", actionId, state });
}
// 仅恢复原动作查询标记。所有业务请求在内存里核验，禁止回退到网络。
export function readOnly(
  read: (kind: "A" | "B" | "receipt", ms: number) => Response | Promise<Response>
) {
  remember(marker, original);
  const start = Date.now();
  const blocked: string[] = [];
  const calls: { kind: string; ms: number }[] = [];
  const live = { A: 0, B: 0, receipt: 0 };
  const fetch = async (path: string, init?: RequestInit) => {
    const url = new URL(path, location.origin);
    const sid = url.searchParams.get("session_id");
    const kind =
      url.pathname === "/m/api/v1/session-messages/guarded" && (sid === "A" || sid === "B")
        ? sid
        : url.pathname === "/m/api/v1/antigravity/receipt" &&
            sid === "A" &&
            url.searchParams.get("action_id") === original
          ? "receipt"
          : null;
    if (
      !kind ||
      url.origin !== location.origin ||
      url.searchParams.get("expected_host_id") !== "host" ||
      (init?.method ?? "GET") !== "GET" ||
      init?.body
    ) {
      blocked.push(path);
      throw Error("unexpected request");
    }
    const ms = Date.now() - start;
    calls.push({ kind, ms });
    if (++live[kind] > 1) blocked.push("overlap " + kind);
    try {
      return await read(kind, ms);
    } finally {
      live[kind]--;
    }
  };
  return { fetch, blocked, calls };
}
