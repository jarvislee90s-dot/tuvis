import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";

export type ReadState = "loading" | "ready" | "empty" | "failed" | "timeout" | "probeBusy";

// 每分区一条有效读取。焦点/轮询合并，写成功或用户显式重试超时请求才允许换代。
// 旧代的定时器、回包和 finally 均不再触碰当前代。
export function useSectionRead<T>(
  read: () => Promise<T>,
  apply: (data: T) => "ready" | "empty",
  visible: () => boolean = () => true
) {
  const [state, setState] = useState<ReadState>("loading");
  const flight = useRef<{ stale: boolean; expired: boolean; retry: boolean } | null>(null);
  const run = useRef(async () => {});
  useLayoutEffect(() => {
    run.current = async () => {
      if (!visible()) return;
      if (flight.current) {
        flight.current.retry = true;
        return;
      }
      const request = { stale: false, expired: false, retry: false };
      flight.current = request;
      const timer = setTimeout(() => {
        if (flight.current === request) {
          request.expired = true;
          request.stale = true;
          setState("timeout");
        }
      }, 10_000);
      try {
        const result = await read();
        if (flight.current === request && !request.stale) setState(apply(result));
      } catch (reason) {
        if (flight.current === request && !request.stale) {
          setState(
            reason === "probe_busy"
              ? "probeBusy"
              : reason === "probe_timeout"
                ? "timeout"
                : "failed"
          );
        }
      } finally {
        clearTimeout(timer);
        if (flight.current === request) {
          flight.current = null;
          if (request.retry && visible()) void run.current();
        }
      }
    };
  });
  useEffect(
    () => () => {
      flight.current = null;
    },
    []
  );
  const refresh = useCallback(() => run.current(), []);
  const invalidate = useCallback(() => {
    if (flight.current) {
      flight.current.stale = true;
      flight.current.retry = false;
    }
  }, []);
  const refreshAfterWrite = useCallback(() => {
    flight.current = null;
    setState("loading");
    void run.current();
  }, []);
  const retry = useCallback(() => {
    if (!flight.current || flight.current.expired) refreshAfterWrite();
  }, [refreshAfterWrite]);
  return { state, refresh, retry, invalidate, refreshAfterWrite };
}

export function failed(state: ReadState) {
  return state === "failed" || state === "timeout" || state === "probeBusy";
}
