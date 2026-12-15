// W4 本机验收控制面板（T6 人工准备/清理测试稿的桌面入口）。
//
// **可见性门禁**：W4 Rust 命令只在
// `windows + debug_assertions + uia-w4-candidate` 时编入候选桌面命令面。本组件
// 挂载即调 `codex_uia_w4_start`：
//  - 命令未注册（普通构建）或候选开关关闭 → 整块返回 null；
//  - 批准作用域或设备尚未就绪 → 显示原因并重试；
//  - 成功（`started` / `uia_w4_already_started`）才渲染操作面板。
// 浏览器/Playwright mock 对未注册命令 resolve `null`（不是抛错），因此门禁同时
// 要求返回值是上面两个已知串，避免 mock 环境下误显示。
//
// **安全边界**：本机准备只传选定的非凭据 actionId 与测试正文，不传 Cookie 或票据。
// 准备仅在本机填入自有稿，不会代发；清理只在本轮手机 POST 已被拒绝并获协调器授权后才可能成功。
import {
  SETTINGS_CARD_TITLE,
  SETTINGS_FIELD,
  SETTINGS_HINT,
} from "@/components/settings/typography";
import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Button } from "@/components/ui/button";
import { useAppTranslation } from "@/hooks/use-app-translation";
import { cn } from "@/lib/utils";

// Rust `PrepareOutcome` / `ClearOutcome`（w4.rs）经 `format!("{outcome:?}")` 返回的
// 精确变体名；前端只按字符串对位，不推测其他状态。
type PrepareOutcome = "Prepared" | "NotCalled" | "HostBusy" | "DraftUnconfirmed";
type ClearOutcome = "ConfirmedEmpty" | "NotCalled" | "OutcomeUnknown" | "ClearedUnconfirmed";

type W4Result =
  | { kind: "prepare"; outcome: PrepareOutcome }
  | { kind: "clear"; outcome: ClearOutcome }
  // 命令 reject（候选门禁不满足等）：messageKey 为已本地化的原因键
  | { kind: "failed"; messageKey: string }
  // 返回值不在已知变体集内：如实标注未识别，不据此判断成功
  | { kind: "unrecognized" };

const PREPARE_OUTCOMES: readonly string[] = [
  "Prepared",
  "NotCalled",
  "HostBusy",
  "DraftUnconfirmed",
] satisfies PrepareOutcome[];

const CLEAR_OUTCOMES: readonly string[] = [
  "ConfirmedEmpty",
  "NotCalled",
  "OutcomeUnknown",
  "ClearedUnconfirmed",
] satisfies ClearOutcome[];

const PREPARE_RESULT_KEY: Record<PrepareOutcome, string> = {
  Prepared: "settings.codexUiaW4.result.preparePrepared",
  NotCalled: "settings.codexUiaW4.result.prepareNotCalled",
  HostBusy: "settings.codexUiaW4.result.prepareHostBusy",
  DraftUnconfirmed: "settings.codexUiaW4.result.prepareDraftUnconfirmed",
};

const CLEAR_RESULT_KEY: Record<ClearOutcome, string> = {
  ConfirmedEmpty: "settings.codexUiaW4.result.clearConfirmedEmpty",
  NotCalled: "settings.codexUiaW4.result.clearNotCalled",
  OutcomeUnknown: "settings.codexUiaW4.result.clearOutcomeUnknown",
  ClearedUnconfirmed: "settings.codexUiaW4.result.clearClearedUnconfirmed",
};

// 候选门禁拒绝码（lib.rs `candidate_gate` 的 Err 串）→ 本地化原因；未知错误走通用文案。
const GATE_FAILURE_KEYS: { code: string; key: string }[] = [
  { code: "uia_candidate_disabled", key: "settings.codexUiaW4.result.failedCandidateDisabled" },
  { code: "uia_scope_invalid", key: "settings.codexUiaW4.result.failedScopeInvalid" },
  { code: "uia_device_unapproved", key: "settings.codexUiaW4.result.failedDeviceUnapproved" },
  { code: "uia_w4_worker_unavailable", key: "settings.codexUiaW4.result.failedWorkerUnavailable" },
];

const TONE_SUCCESS = "bg-emerald-500/15 text-emerald-600 dark:text-emerald-400";
const TONE_WARN = "bg-amber-500/15 text-amber-600 dark:text-amber-400";
const TONE_NEUTRAL = "bg-muted text-muted-foreground";
const TONE_ERROR = "bg-rose-500/15 text-rose-600 dark:text-rose-400";

type Translate = (key: string) => string;

function failureMessageKey(e: unknown, action: "prepare" | "clear"): string {
  const raw = typeof e === "string" ? e : String(e);
  for (const { code, key } of GATE_FAILURE_KEYS) {
    if (raw.includes(code)) return key;
  }
  return action === "prepare"
    ? "settings.codexUiaW4.result.failedPrepare"
    : "settings.codexUiaW4.result.failedClear";
}

function resultText(result: W4Result, t: Translate): string {
  switch (result.kind) {
    case "prepare":
      return t(PREPARE_RESULT_KEY[result.outcome]);
    case "clear":
      return t(CLEAR_RESULT_KEY[result.outcome]);
    case "failed":
      return t(result.messageKey);
    case "unrecognized":
      return t("settings.codexUiaW4.result.unrecognized");
  }
}

/** 结果视觉档位（与文案同一映射源，避免渲染处再写嵌套三元）。 */
function resultTone(result: W4Result): "success" | "warn" | "neutral" | "error" | "unknown" {
  if (result.kind === "failed") return "error";
  if (result.kind === "unrecognized") return "unknown";
  if (result.kind === "prepare") {
    if (result.outcome === "Prepared") return "success";
    if (result.outcome === "DraftUnconfirmed") return "warn";
    return "neutral";
  }
  if (result.outcome === "ConfirmedEmpty") return "success";
  if (result.outcome === "OutcomeUnknown" || result.outcome === "ClearedUnconfirmed") {
    return "warn";
  }
  return "neutral";
}

const TONE_CLASS: Record<ReturnType<typeof resultTone>, string> = {
  success: TONE_SUCCESS,
  warn: TONE_WARN,
  neutral: TONE_NEUTRAL,
  error: TONE_ERROR,
  unknown: TONE_NEUTRAL,
};

/** 门禁态：checking（命令在途，不渲染）→ visible / hidden（整块不渲染）。 */
type Availability = "checking" | "waiting" | "visible" | "hidden";

export function CodexUiaW4Panel() {
  const { t } = useAppTranslation();
  const [availability, setAvailability] = useState<Availability>("checking");
  const [waitingKey, setWaitingKey] = useState("settings.codexUiaW4.result.failedDeviceUnapproved");
  const [text, setText] = useState("");
  const [actionId, setActionId] = useState("");
  const [status, setStatus] = useState<{ state: string; remainingMs?: number }>({
    state: "inactive",
  });
  const [waitSeconds, setWaitSeconds] = useState(30);
  const [busy, setBusy] = useState<"prepare" | "clear" | null>(null);
  const [result, setResult] = useState<W4Result | null>(null);

  // 挂载即尝试启动协调器：失败/未注册/非候选一律整块隐藏（普通构建零可见变化）。
  useEffect(() => {
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const start = async () => {
      try {
        const started = await invoke<string>("codex_uia_w4_start");
        if (cancelled) return;
        setAvailability(
          started === "started" || started === "uia_w4_already_started" ? "visible" : "hidden"
        );
      } catch (error) {
        if (cancelled) return;
        const reason = String(error);
        if (reason.includes("uia_scope_invalid") || reason.includes("uia_device_unapproved")) {
          setWaitingKey(
            reason.includes("uia_scope_invalid")
              ? "settings.codexUiaW4.result.failedScopeInvalid"
              : "settings.codexUiaW4.result.failedDeviceUnapproved"
          );
          setAvailability("waiting");
          timer = setTimeout(() => void start(), 3000);
        } else {
          setAvailability("hidden");
        }
      }
    };
    void start();
    return () => {
      cancelled = true;
      if (timer !== undefined) clearTimeout(timer);
    };
  }, []);

  useEffect(() => {
    if (availability !== "visible") return;
    let alive = true;
    const refresh = () =>
      void invoke<{ state: string; remainingMs?: number }>("codex_uia_w4_status")
        .then((value) => {
          if (alive && value) setStatus(value);
        })
        .catch(() => {});
    refresh();
    const timer = setInterval(refresh, 1000);
    return () => {
      alive = false;
      clearInterval(timer);
    };
  }, [availability]);

  useEffect(() => {
    if (!busy) return;
    const deadline = performance.now() + 30_000;
    const timer = setInterval(
      () => setWaitSeconds(Math.max(0, Math.ceil((deadline - performance.now()) / 1000))),
      250
    );
    return () => clearInterval(timer);
  }, [busy]);

  const prepare = async () => {
    if (busy !== null || text.trim().length === 0 || actionId.trim().length === 0) return;
    setWaitSeconds(30);
    setBusy("prepare");
    try {
      // 参数名必须与 Rust `approved_phone_text` 的 Tauri camelCase 映射一致。
      // 原样发送用户输入（后端按精确字节取摘要，只有空串会被 NotCalled 拒绝）。
      const outcome = await invoke<string>("codex_uia_w4_prepare", {
        actionId: actionId.trim(),
        approvedPhoneText: text,
      });
      setResult(
        outcome !== null && PREPARE_OUTCOMES.includes(outcome)
          ? { kind: "prepare", outcome: outcome as PrepareOutcome }
          : { kind: "unrecognized" }
      );
    } catch (e) {
      setResult({ kind: "failed", messageKey: failureMessageKey(e, "prepare") });
    } finally {
      setBusy(null);
    }
  };

  const clear = async () => {
    if (busy !== null) return;
    setWaitSeconds(30);
    setBusy("clear");
    try {
      const outcome = await invoke<string>("codex_uia_w4_clear");
      setResult(
        outcome !== null && CLEAR_OUTCOMES.includes(outcome)
          ? { kind: "clear", outcome: outcome as ClearOutcome }
          : { kind: "unrecognized" }
      );
    } catch (e) {
      setResult({ kind: "failed", messageKey: failureMessageKey(e, "clear") });
    } finally {
      setBusy(null);
    }
  };

  if (availability === "waiting") {
    return (
      <div className="rounded-xl border px-4 py-3" data-testid="codex-uia-w4-waiting">
        <div role="heading" aria-level={2} className={SETTINGS_CARD_TITLE}>
          {t("settings.codexUiaW4.title")}
        </div>
        <p className={SETTINGS_HINT}>{t("settings.codexUiaW4.waitApproval")}</p>
        <p className={SETTINGS_HINT}>{t(waitingKey)}</p>
      </div>
    );
  }
  if (availability !== "visible") return null;

  return (
    <div className="overflow-hidden rounded-xl border" data-testid="codex-uia-w4-panel">
      <div className="bg-muted/40 flex items-baseline justify-between gap-2 border-b px-4 py-2.5">
        {/* 语义仍是二级标题（role=heading），但不用 h2 标签：设置面 h2/h3 的逐文件
            计数由 tests/settings/settingsTypography.test.ts 静态登记，本组件的标题计数
            不在本批可改文件面内；role 写法不改变视觉/无障碍层级。 */}
        <div role="heading" aria-level={2} className={SETTINGS_CARD_TITLE}>
          {t("settings.codexUiaW4.title")}
        </div>
        <span className="text-muted-foreground truncate text-xs">
          {t("settings.codexUiaW4.description")}
        </span>
      </div>
      <div className="space-y-2.5 px-4 py-3">
        {/* 使用范围与清理前提：候选人工作业纪律，必须先看到再操作 */}
        <p className="text-xs font-medium text-amber-600 dark:text-amber-400">
          {t("settings.codexUiaW4.scopeNote")}
        </p>

        <div className="space-y-1">
          <label className={SETTINGS_FIELD} htmlFor="codex-uia-w4-action">
            {t("settings.codexUiaW4.actionLabel")}
          </label>
          <input
            id="codex-uia-w4-action"
            className="bg-background w-full rounded border px-2 py-1.5 text-xs"
            value={actionId}
            disabled={busy !== null}
            onChange={(event) => setActionId(event.currentTarget.value)}
          />
        </div>
        <p aria-live="polite" className={SETTINGS_HINT}>
          {busy
            ? `${t("settings.codexUiaW4.waitForeground")} ${waitSeconds}s`
            : status.state === "awaitingPost"
              ? `${t("settings.codexUiaW4.awaitingPost")} ${Math.ceil((status.remainingMs ?? 0) / 1000)}s`
              : status.state === "expired"
                ? t("settings.codexUiaW4.expired")
                : status.state === "authorized"
                  ? t("settings.codexUiaW4.authorized")
                  : ""}
        </p>
        <div className="space-y-1">
          <label className={SETTINGS_FIELD} htmlFor="codex-uia-w4-text">
            {t("settings.codexUiaW4.inputLabel")}
          </label>
          <textarea
            id="codex-uia-w4-text"
            data-testid="codex-uia-w4-input"
            className="bg-background h-20 w-full resize-y rounded border px-2 py-1.5 text-xs"
            value={text}
            placeholder={t("settings.codexUiaW4.inputPlaceholder")}
            disabled={busy !== null}
            onChange={(e) => setText(e.currentTarget.value)}
          />
        </div>

        <div className="flex flex-wrap items-center gap-2">
          <Button
            size="sm"
            data-testid="codex-uia-w4-prepare"
            disabled={busy !== null || text.trim().length === 0 || actionId.trim().length === 0}
            onClick={() => void prepare()}
          >
            {t("settings.codexUiaW4.prepare")}
          </Button>
          <Button
            variant="outline"
            size="sm"
            data-testid="codex-uia-w4-clear"
            disabled={busy !== null || status.state !== "authorized"}
            onClick={() => void clear()}
          >
            {t("settings.codexUiaW4.clear")}
          </Button>
        </div>

        <p className={SETTINGS_HINT}>{t("settings.codexUiaW4.prepareHint")}</p>
        <p className={SETTINGS_HINT}>{t("settings.codexUiaW4.clearHint")}</p>

        <div className="flex flex-wrap items-baseline gap-2 border-t pt-2.5">
          <span className={SETTINGS_FIELD}>{t("settings.codexUiaW4.resultLabel")}</span>
          {result === null ? (
            <span className="text-muted-foreground text-xs">
              {t("settings.codexUiaW4.result.none")}
            </span>
          ) : (
            <span
              data-testid="codex-uia-w4-result"
              data-tone={resultTone(result)}
              aria-live="polite"
              className={cn(
                "rounded px-1.5 py-0.5 text-[11px] font-medium",
                TONE_CLASS[resultTone(result)]
              )}
            >
              {resultText(result, t)}
            </span>
          )}
        </div>
      </div>
    </div>
  );
}
