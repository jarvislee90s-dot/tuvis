import { useEffect, useRef, useState } from "react";
import { currentConfirmedHostId } from "./api";

type Phase =
  "checking" | "unavailable" | "ready" | "stopping" | "stopped" | "unconfirmed" | "failed";

export function useClaudeStop(
  sessionId: string,
  expectedHostId: string | undefined,
  pid: number | undefined,
  empty: boolean
) {
  const target =
    expectedHostId &&
    expectedHostId === currentConfirmedHostId() &&
    pid &&
    Number.isSafeInteger(pid) &&
    pid > 0
      ? JSON.stringify({ sessionId, agentType: "claude", expectedHostId, pid })
      : null;
  const [state, setState] = useState<{ target: string | null; phase: Phase; token?: string }>({
    target: null,
    phase: "checking",
  });
  const phase = state.target === target ? state.phase : "checking";
  const lock = useRef<symbol | null>(null);
  useEffect(() => {
    lock.current = null;
    setState({ target, phase: "checking" });
  }, [target]);
  const [visible, setVisible] = useState(() => !document.hidden);
  useEffect(() => {
    const change = () => setVisible(!document.hidden);
    document.addEventListener("visibilitychange", change);
    return () => document.removeEventListener("visibilitychange", change);
  }, []);
  // 只恢复预检。新回合可能在两次投影之间启动，不能永久锁住同一进程。
  useEffect(() => {
    if (!target || (phase !== "failed" && phase !== "unconfirmed" && phase !== "stopped")) return;
    const timer = setTimeout(() => {
      lock.current = null;
      setState({ target, phase: "checking" });
    }, 10000);
    return () => clearTimeout(timer);
  }, [target, phase]);
  const probing =
    visible && empty && (phase === "checking" || phase === "unavailable" || phase === "ready");
  useEffect(() => {
    if (!target || !probing) return;
    let active = true;
    let misses = 0;
    let timer: ReturnType<typeof setTimeout>;
    async function preview() {
      let token;
      try {
        const response = await fetch("/m/api/v1/session-stop/preview", {
          method: "POST",
          redirect: "error",
          headers: { "content-type": "application/json" },
          body: target,
          signal: AbortSignal.timeout(5000),
        });
        if (response.ok) token = (await response.json()).stopToken;
      } catch {
        /* 未验证时保持禁用 */
      }
      if (!active || !target || lock.current) return;
      // 前台回合可能只持续数秒；首次扫描早于终端重绘时快速补查。
      // 只有只读预检可重试，拿到令牌后降频，点击时仍由宿主复核。
      if (typeof token === "string" && token.trim()) {
        misses = 0;
        setState({ target, phase: "ready", token });
        timer = setTimeout(preview, 10000);
      } else {
        misses += 1;
        setState({ target, phase: misses < 3 ? "checking" : "unavailable" });
        timer = setTimeout(preview, misses === 1 ? 350 : misses === 2 ? 800 : 3000);
      }
    }
    void preview();
    return () => {
      active = false;
      clearTimeout(timer);
    };
  }, [target, probing]);
  useEffect(() => {
    if ((!visible || !empty) && phase === "ready") setState({ target, phase: "checking" });
  }, [visible, empty, phase, target]);
  async function stop() {
    if (
      !target ||
      document.hidden ||
      !empty ||
      phase !== "ready" ||
      !state.token ||
      lock.current ||
      expectedHostId !== currentConfirmedHostId()
    )
      return;
    const request = Symbol();
    lock.current = request;
    setState({ target, phase: "stopping" });
    let result: Phase = "unconfirmed";
    try {
      const response = await fetch("/m/api/v1/session-stop", {
        method: "POST",
        redirect: "error",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ ...JSON.parse(target), stopToken: state.token }),
        signal: AbortSignal.timeout(15000),
      });
      if (response.status === 409) result = "failed";
      else if (response.ok && (await response.json()).status === "stopped") result = "stopped";
    } catch {
      /* 回执丢失，禁止重投 */
    }
    if (lock.current === request) setState({ target, phase: result });
  }
  return { phase, stop, hasTarget: target !== null };
}
