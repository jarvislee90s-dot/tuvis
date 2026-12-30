import fs from "node:fs";
import path from "node:path";
import os from "node:os";
export default {
  id: "tuvis-test-local-session-selector",
  setup(ctx) {
    const root = process.env.R3_LIVE_ROOT;
    if (
      !root ||
      !/^\/private\/tmp\/r3oc\.[a-zA-Z0-9]{6}$/.test(root) ||
      os.homedir() !== root + "/h" ||
      fs.readFileSync(root + "/.r3-owner", "utf8").trim() !== "isolated-r3-only"
    )
      return () => {};
    const cold = process.env.R3_COLD === "1";
    const suffix = cold ? "-" + process.pid : "";
    const file = path.join(root, ".nav-live" + suffix);
    const choose = path.join(root, ".nav-choose" + suffix);
    const ids = path.join(root, ".nav-ids");
    let last = 0,
      seq = 0,
      error = null,
      running = false;
    const publish = (val) => {
      fs.writeFileSync(file + ".next", JSON.stringify(val), { mode: 0o600 });
      fs.renameSync(file + ".next", file);
    };
    const timer = setInterval(async () => {
      if (running) return;
      running = true;
      try {
        if (cold && !fs.existsSync(ids)) return;
        const sessions = JSON.parse(
          cold ? fs.readFileSync(ids, "utf8") : (process.env.R3_NAV_SESSIONS ?? "[]")
        );
        if (
          !Array.isArray(sessions) ||
          sessions.length !== 2 ||
          sessions[0] === sessions[1] ||
          !sessions.every((id) => /^ses_[a-zA-Z0-9_-]+$/.test(id))
        )
          return;
        const router = ctx.ui.router;
        const current = router.current();
        const own = current.type === "home" ? -1 : sessions.indexOf(current.sessionID);
        const op = typeof router.navigate === "function";
        const sample = {
          tui: process.pid,
          seq: ++seq,
          current: own,
          home: current.type === "home",
          session: current.type === "session",
          canNavigate: op,
          argc: op ? router.navigate.length : -1,
          routerKeys: Object.keys(router).sort(),
          last,
          error,
        };
        publish(sample);
        if (!op || !(sample.home || (sample.session && own >= 0)) || !fs.existsSync(choose)) return;
        const next = Number(fs.readFileSync(choose, "utf8"));
        if (!(next === 1 || next === 2) || (cold ? next <= last : next !== last + 1)) return;
        last = next;
        await router.navigate({ type: "session", sessionID: sessions[next - 1] });
      } catch (e) {
        error = e?.name || "exception";
        publish({ tui: process.pid, seq: ++seq, last, error });
      } finally {
        running = false;
      }
    }, 125);
    return () => clearInterval(timer);
  },
};
