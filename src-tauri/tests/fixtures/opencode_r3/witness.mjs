// 只读见证，仅看当前 TUI 已选择的原生会话。
import fs from "node:fs";
export default {
  id: "tuvis-r3-read-only",
  setup(ctx) {
    const home = process.env.HOME;
    const candidate = home?.match(/^(\/private\/tmp\/r3oc\.[a-zA-Z0-9]{6})\/h$/)?.[1];
    const managed =
      !process.env.R3_LIVE_ROOT &&
      candidate &&
      fs.realpathSync(home) === home &&
      fs.readFileSync(candidate + "/.r3-owner", "utf8") === "isolated-r3-only\n";
    const root = process.env.R3_LIVE_ROOT ?? (managed && candidate);
    if (!root || process.env.HOME !== root + "/h") return;
    const dest = root + "/.witness-" + process.pid;
    const interactive = process.env.R3_INTERACTION_PROOF === "1";
    const decisions = [];
    const observe = pendingTrace();
    const off =
      interactive &&
      ctx.data.listen((e) => {
        if (!["permission.replied", "form.replied"].includes(e.name)) return;
        const data = e.details?.data;
        const route = ctx.ui.router.current();
        if (route.type !== "session" || route.sessionID !== data?.sessionID) return;
        const form = e.name === "form.replied";
        decisions.push({
          sid: data.sessionID,
          kind: form ? "form" : "permission",
          obj: form ? data.id : data.requestID,
          value: form ? data.answer : data.reply,
          event: e.details.id,
          directory: e.details.location?.directory,
        });
      });
    let busy = false,
      seq = 0;
    const timer = setInterval(async () => {
      if (busy) return;
      busy = true;
      try {
        const route = ctx.ui.router.current();
        if (route.type !== "session") return;
        const sid = route.sessionID;
        const extended = process.env.R3_MODE_PROOF === "1";
        const session = extended ? await ctx.data.session.get(sid) : undefined;
        if (extended && (session?.id !== sid || !session.time)) return;
        let pending, trace;
        if (interactive) {
          pending = {};
          for (const role of ["form", "permission"]) {
            const list = await ctx.data.session[role].list(sid);
            trace = observe(sid, role, list);
            pending[role] = Array.isArray(list)
              ? list.map((row) => [row?.id, row?.sessionID])
              : null;
          }
        }
        const rows = await ctx.data.session.message.list(sid);
        if (!Array.isArray(rows) || ctx.ui.router.current().sessionID !== sid) return;
        const users = rows.filter((m) => m.type === "user").map((m) => m.id);
        const replies = replyIds(rows);
        fs.writeFileSync(
          dest + ".next",
          JSON.stringify({
            sid,
            pending,
            ...trace,
            decisions: interactive ? decisions : undefined,
            users,
            replies,
            seq: ++seq,
            agent: extended ? (session.agent ?? null) : undefined,
            busy: extended ? (session.time.busy ?? 0) > (session.time.idle ?? 0) : undefined,
            records:
              process.env.R3_SHARED === "1" || managed
                ? rows.map(({ id, type, text, content, files, agent, outcome }) => ({
                    id,
                    type,
                    text,
                    content,
                    files,
                    agent: extended ? agent : undefined,
                    outcome: extended ? outcome : undefined,
                  }))
                : undefined,
          }),
          {
            mode: 0o600,
          }
        );
        fs.renameSync(dest + ".next", dest);
      } finally {
        busy = false;
      }
    }, 120);
    return () => {
      clearInterval(timer);
      if (typeof off === "function") off();
    };
  },
};

export function replyIds(rows) {
  const assistants = rows.filter((m) => m.type === "assistant");
  if (assistants.length !== 1) return [];
  const content = assistants[0].content;
  if (!Array.isArray(content) || content.length !== 1) return [];
  if (content[0]?.type !== "text" || content[0]?.text !== "isolated stub response") return [];
  return [assistants[0].id];
}

export function pendingTrace() {
  // 见证文件只保存最新帧。保留曾出现的类别与矛盾标志，不写历史对象或题面。
  const seen = new Map();
  const closed = new Set();
  let owner,
    invalid = false;
  return (sid, role, list) => {
    owner ??= sid;
    if (owner !== sid || (list != null && !Array.isArray(list))) invalid = true;
    if (Array.isArray(list) && list.length) {
      const item = list[0];
      if (
        list.length !== 1 ||
        !item?.id ||
        typeof item.id !== "string" ||
        item.sessionID !== sid ||
        closed.has(role) ||
        (seen.has(role) && seen.get(role) !== item.id)
      )
        invalid = true;
      seen.set(role, item?.id);
    } else if (seen.has(role)) {
      if (list == null) invalid = true;
      closed.add(role);
    }
    return { seen: [...seen.keys()], invalid };
  };
}
