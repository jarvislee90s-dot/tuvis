import { useCallback, useEffect, useRef, useState } from "react";
import i18n from "@/i18n";
import { ApiError, fetchPairStatus, pairWithPin } from "./api";

interface PairPageProps {
  /** 配对成功后回调：App 重新探测并切换到已配对态 */
  onPaired: () => void;
  /** M5 P3-b：App 级配对探测进行中（paired===null）——渲染连接指示器而非密码
   *  表单，区分「探测中」与「未配对」（实测走隧道探测有一二十秒延迟，探测期
   *  出密码页像「时滞掉线」）；探测完成（true/false）后按状态正常渲染 */
  probing?: boolean;
  /** T2 2.1：App 刷新/重开后由 `/pair/status` 恢复出的「已配对、待本机批准」态。
   *  与 PIN 成功后的内部等待态同形——保留原 Cookie 与设备身份，不重输 PIN。 */
  pending?: boolean;
  /** 首次状态查询网络异常/5xx：探测页显示重试提示（App 定时重查，不挂 Board）。 */
  probeNetworkError?: boolean;
  /** 等待态下服务端明确判定设备已吊销/失效：由 App 清等待态回 PIN 表单。
   *  网络错误不会触发本回调（不能把网络错误当吊销）。 */
  onPairingRevoked?: () => void;
  /** 原 Cookie 恢复批准（App 从 /pair/status 恢复出的 pending 等待页）专用回调。
   *  与新 PIN 成功的 onPaired 分开：前者保草稿所有者/版本与原动作，后者按
   *  新凭据规则清理旧分区。缺省回落到 onPaired（独立挂载兼容）。 */
  onRestoredPaired?: () => void;
  titleRef?: React.RefObject<HTMLHeadingElement | null>;
}

type PairStatus = "idle" | "pairing" | "ok";

/** 待本机批准时的最小状态轮询间隔（克制频率；页面卸载/离开等待态即停）。 */
const PAIR_STATUS_POLL_MS = 2500;

// M5 A7（线稿 v5 移动端配对页）：密码单入口——旧「请求接入 / 4 位确认码」UI 与
// 扫码 token 流（#token=）随 M4 审批制一并下线，扫码参数改为 #pin=<密码>。
// 错误文案按 /pair/pin 响应分診（401 invalid_pin+remaining / 429 retryAfter /
// pin_not_set / cap_full / 网络异常），逐字口径见 describePairError。
// T1/T2：Windows UIA 候选 PIN 成功但本机未批准时进入等待态——只轮询
// `/pair/status`（不取业务数据、不刷新、保留 Cookie），批准后同一页面进看板；
// 只有服务端明确 401/403 才清配对状态回 PIN，网络错误保持等待并重试。
// 文案走 mobile.pair.* 双语键（三终端语言自适应 M5）；P8f 双态配色与 Board.tsx 同口径。
export default function PairPage({
  onPaired,
  probing = false,
  pending = false,
  probeNetworkError = false,
  onPairingRevoked,
  onRestoredPaired,
  titleRef,
}: PairPageProps) {
  const [pin, setPin] = useState("");
  const [status, setStatus] = useState<PairStatus>("idle");
  const [msg, setMsg] = useState(""); // 错误/提示行
  const [autoFill, setAutoFill] = useState(false); // 扫码路径：已自动填入提示
  // 候选 PIN 成功但本机未批准：进入等待态（保留刚下发的 Cookie/设备身份）
  const [waiting, setWaiting] = useState(false);
  // 等待态里的网络/瞬态错误：只提示重试，绝不当成吊销
  const [waitNetworkError, setWaitNetworkError] = useState(false);
  // StrictMode 下 effect 会双触发，防扫码 pin 重复提交（重复提交会烧限速次数）
  const autoSubmitted = useRef(false);
  // 等待态轮询只允许触发一次「批准生效」回调（防两个在飞查询重复 reset 草稿）
  const approvedHandled = useRef(false);

  const showWaiting = pending || waiting;

  const submit = useCallback(
    async (raw: string) => {
      const p = raw.trim();
      // 扫码坏链防御（手输路径按钮已禁用，到不了这里）：不发注定失败的请求
      if (!/^\d{4}$/.test(p)) {
        setStatus("idle");
        setMsg(i18n.t("mobile.pair.error.badPinInLink"));
        return;
      }
      setStatus("pairing");
      setMsg("");
      try {
        const r = await pairWithPin(p);
        if (r.ok) {
          if (r.approved === false) {
            // 候选：已配对、待本机批准——不取业务数据，进入最小状态轮询
            setStatus("idle");
            setWaitNetworkError(false);
            setWaiting(true);
            return;
          }
          setStatus("ok");
          onPaired();
          return;
        }
      } catch (e) {
        setStatus("idle");
        setMsg(describePairError(e));
        return;
      }
      setStatus("idle");
      setMsg(i18n.t("mobile.pair.error.failed"));
    },
    [onPaired]
  );

  // 等待本机批准：只发最小状态查询；批准 → 进看板，明确吊销 → 回 PIN。
  // unsupported（旧后端无端点）与网络错误都保持等待，不能误判成吊销。
  useEffect(() => {
    if (!showWaiting) return;
    let alive = true;
    let timer: ReturnType<typeof setTimeout> | null = null;
    const schedule = () => {
      if (!alive) return;
      timer = setTimeout(() => void poll(), PAIR_STATUS_POLL_MS);
    };
    const poll = async () => {
      timer = null;
      try {
        const result = await fetchPairStatus();
        if (!alive) return;
        if (result.state === "paired") {
          if (result.approved) {
            // 批准生效：同一页面交给 App 翻看板（不刷新、不重输 PIN）。
            // pending=true = 原 Cookie 恢复出的等待页（App 已持有旧草稿/原动作），
            // 必须走恢复回调；内部 waiting 才是新 PIN 建立配对，按新凭据清旧分区。
            if (!approvedHandled.current) {
              approvedHandled.current = true;

              // 括号不可省：`a ?? b()` 会把 b 调用掉却不调用 a
              if (pending) (onRestoredPaired ?? onPaired)();
              else onPaired();
            }
            return;
          }
          setWaitNetworkError(false);
        } else if (result.state === "unpaired") {
          // 服务端明确 401/403：真吊销/设备失效——清等待态回 PIN 表单
          setWaiting(false);
          setWaitNetworkError(false);
          setStatus("idle");
          setMsg(i18n.t("mobile.pair.error.revoked"));
          onPairingRevoked?.();
          return;
        }
        // unsupported：保持等待，下一拍再查（不拿旧后端/畸形响应当吊销）
      } catch {
        if (!alive) return;
        setWaitNetworkError(true);
      }
      schedule();
    };
    void poll();
    return () => {
      alive = false;
      if (timer) clearTimeout(timer);
    };
  }, [showWaiting, pending, onPaired, onPairingRevoked, onRestoredPaired]);

  useEffect(() => {
    if (autoSubmitted.current) return;
    autoSubmitted.current = true;
    const hash = window.location.hash;
    if (!hash.startsWith("#pin=")) return;
    const p = decodeURIComponent(hash.slice("#pin=".length));
    // 提交前清掉 hash，避免刷新/回退重复提交（重复提交会烧限速次数）
    window.history.replaceState(null, "", window.location.pathname + window.location.search);
    setPin(p);
    setAutoFill(true);
    void submit(p);
  }, [submit]);

  return (
    <div className="flex min-h-screen flex-col items-center justify-center bg-[var(--pg)] px-6 text-[var(--tx)]">
      <div className="w-full max-w-xs">
        <h1 ref={titleRef} tabIndex={-1} className="text-xl font-semibold text-[var(--tx)]">
          {showWaiting ? i18n.t("mobile.pair.pendingTitle") : i18n.t("mobile.pair.title")}
        </h1>
        {/* M5 P3-b：探测期（paired===null）渲染连接指示器而非密码表单——区分
            「探测中」与「未配对」，隧道场景探测可达一二十秒；副标题随态切换 */}
        {probing ? (
          <>
            <p className="mt-1 text-sm text-[var(--mut)]">
              {probeNetworkError
                ? i18n.t("mobile.pair.probeNetwork")
                : i18n.t("mobile.pair.probing")}
            </p>
            <div
              data-testid="probe-indicator"
              className="mt-8 flex items-center justify-center gap-2"
            >
              <span className="h-2.5 w-2.5 animate-pulse rounded-full bg-[var(--cb)]" />
              <span className="text-sm text-[var(--mut)]">{i18n.t("mobile.pair.connecting")}</span>
            </div>
          </>
        ) : showWaiting ? (
          <>
            <p className="mt-1 text-sm text-[var(--mut)]">{i18n.t("mobile.pair.pendingBody")}</p>
            <div data-testid="pair-pending" className="mt-8 flex items-center justify-center gap-2">
              <span className="h-2.5 w-2.5 animate-pulse rounded-full bg-[var(--cb)]" />
              <span className="text-sm text-[var(--mut)]">
                {waitNetworkError
                  ? i18n.t("mobile.pair.pendingNetwork")
                  : i18n.t("mobile.pair.pendingChecking")}
              </span>
            </div>
            <p className="mt-4 text-center text-xs text-[var(--mut)]">
              {i18n.t("mobile.pair.pendingKeepOpen")}
            </p>
          </>
        ) : (
          <>
            <p className="mt-1 text-sm text-[var(--mut)]">{i18n.t("mobile.pair.subtitle")}</p>
            <form
              onSubmit={(e) => {
                e.preventDefault();
                void submit(pin);
              }}
            >
              <input
                value={pin}
                onChange={(e) => {
                  setPin(e.target.value);
                  if (msg) setMsg("");
                }}
                placeholder="0000"
                type="password"
                inputMode="numeric"
                maxLength={4}
                autoComplete="off"
                autoCapitalize="off"
                spellCheck={false}
                data-testid="pin-input"
                className="mt-5 w-full rounded-lg border border-[var(--cb)] bg-[var(--cbg)] py-2.5 text-center font-mono text-xl tracking-[10px] text-[var(--tx)] focus:border-[var(--cb)] focus:outline-none"
              />
              {autoFill && status === "pairing" && (
                <p
                  data-testid="autofill-hint"
                  className="mt-2 text-center text-xs text-emerald-600 dark:text-emerald-400"
                >
                  {i18n.t("mobile.pair.autofillHint")}
                </p>
              )}
              <button
                type="submit"
                disabled={pin.trim().length !== 4 || status === "pairing"}
                className="mt-4 w-full rounded-lg bg-[var(--btnp)] py-2.5 text-sm font-medium text-[var(--btnpt)] disabled:opacity-50"
              >
                {status === "pairing"
                  ? i18n.t("mobile.pair.entering")
                  : i18n.t("mobile.pair.enter")}
              </button>
            </form>
            {status === "idle" && msg && (
              <p data-testid="pair-error" className="mt-4 text-sm text-rose-700 dark:text-rose-400">
                {msg}
              </p>
            )}
          </>
        )}
        {status === "ok" && !showWaiting && (
          <p className="mt-4 text-sm text-emerald-700 dark:text-emerald-400">
            {i18n.t("mobile.pair.success")}
          </p>
        )}
        {!showWaiting && (
          <p className="mt-10 text-center text-xs text-[var(--mut)]">
            {i18n.t("mobile.pair.scanHint")}
          </p>
        )}
      </div>
    </div>
  );
}

/** /pair/pin 错误分診（线稿口径）：剩余次数 / 锁定分钟 / 未设密码 / 设备满 / 网络。
 *  非 JSON 错误体（data=null）按状态码兜底；未知组合统一「配对失败」。
 *  文案走 mobile.pair.error.* 双语键（g5：错误类文案不私造硬编码）。 */
function describePairError(e: unknown): string {
  if (!(e instanceof ApiError) || e.status === null) {
    return i18n.t("mobile.pair.error.network");
  }
  const data = (e.data ?? {}) as { error?: string; remaining?: number; retryAfter?: number };
  if (data.error === "invalid_pin") {
    if (typeof data.remaining === "number" && data.remaining > 0) {
      return i18n.t("mobile.pair.error.invalidPinRemaining", { remaining: data.remaining });
    }
    return i18n.t("mobile.pair.error.invalidPinLocked");
  }
  if (e.status === 429 && typeof data.retryAfter === "number") {
    // 服务端给秒，人读分钟（向上取整，最少 1——「还有 40 秒」显示成 0 分钟是反直觉的）
    const mins = Math.max(1, Math.ceil(data.retryAfter / 60));
    return i18n.t("mobile.pair.error.rateLimited", { minutes: mins });
  }
  if (data.error === "pin_not_set") return i18n.t("mobile.pair.error.pinNotSet");
  if (data.error === "cap_full") return i18n.t("mobile.pair.error.capFull");
  return i18n.t("mobile.pair.error.failed");
}
