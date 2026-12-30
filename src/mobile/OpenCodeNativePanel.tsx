// OpenCode 原生交互区（计划任务 9/10）：原生视图 + 待答表单与审批 + 原生 inbox + 原生发送。
//
// 任务 10 追加的两条入口（都只走 `POST /opencode/actions`，**不复用**旧终端审批/问答端点）：
// - 待答表单：挂 `OpenCodeQuestionGroupCard`（组内草稿、必答校验、冻结提交都在那张卡里）；
//   能力 `answer_group` 未放行时**不挂可写卡**，只留只读说明与受控原因词；
// - 审批：`decide` 只发 `once`/`always`/`reject` 中后端在 `decisions` 里列出、且本窗逐操作
//   能力已放行的词（`always` 单独映射 `permission_always`）；**点击决定本身就是明确确认**
//   （不加统一二次确认对话框）。结论只以原生投影为准，不判断是哪一端先完成。
//
// 与旧终端写链的边界（宪法「动作已发但结果不明，不切到按键路径重发」）：
// - 本组件**只**走 `POST /opencode/actions`（唯一原生写入口）；不调用任何旧终端注入端点
//   （session-send / approve / question-answer / mode-switch 一律零调用）；
// - 旧写控件（QuestionCard / ApproveCard / ModeBar）在原生路由下**不挂载**（由
//   SessionDetail 按路由门控），这里只**如实说明**本批未接入的能力，不用旧按键顶替；
// - `unconfirmed` / `dispatching`（以及网络层未知）只给**核对**（只读 verify），
//   绝不出现「重发」按钮；`sessionStorage` 只有两类恢复锚，值都只含 id：
//   发送锚（单个 actionId）与动作锚列表（`{actionId,kind,targetId,at}`），**不存答案/正文/附件/绑定凭据**。
//
// N4 拆分（已受理 ≠ 结果未知）：
// - `acknowledged` **且带精确 nativeId**（后端 send_outcome/verify_send 在精确 inbox id
//   命中时返回，优先复用）= **已证受理**：本条不再算「结果未知」——单一发送锚解除
//   （Unknown 锚只保护它自己那条），转成锚列表里的 `send` 行（「已受理」区），
//   每行默认只保留**只读核对**入口；**当前有效绑定上的已证受理允许新意图**
//   （忙态可显式插队，新动作 ID）。缺 nativeId 的 acknowledged 一律保守按未知处理。
// - M3（P1-c）补口：已受理行的锁定代际经账本宣告死亡（`runtimeDead` 呈现面：登记
//   文件 + 进程事实无法证明「行代际 = 当前活代际」，与 confirm-unknown 权威闸同一
//   判定惯例）⇒ 该行补挂既有「确认终态未知并解锁重选」出口（普通与 steer 一致）；
//   **非死代际只有核对按钮**。确认后行转 `unknown_confirmed` 归档态：锚行移除、
//   未决谓词解除、重选可用，全程零重投；权威闸（fail-closed 409）仍在后端端点。
// - `unconfirmed` / `dispatching` / 网络层未知 ⇒ 维持该发送锚的保护（锁发送，
//   出口只有核对 / 明确放弃 / 确认终态未知）；恢复出来的旧锚在读到账本证据前保守处理。
//
// 状态机（点击发送 → 收敛）：
//   idle → sending（正文/附件在点击帧冻结）→
//     confirmed | settled        → 已确认/已定案（清空「点击时那一份」冻结稿）
//     acknowledged+nativeId      → 已证受理（回执「OpenCode 已受理，等待处理」；
//                                  冻结稿同 queued 语义消费；不锁新发送）
//     acknowledged（无 nativeId）| dispatching | unconfirmed → 未确认（保留草稿与恢复锚；
//                                  发送键**禁用**，出口：只读核对 / 明确放弃本次核对）
//     not_sent | not_accepted    → 零写出（保留草稿，可编辑后重新发送 = 新动作）
//     受控 4xx/409               → 零写出，按受控码文案（恢复锚清除）
//     网络层异常                 → 结果不明（与未确认同路：锚保留 + 禁用发送 + 两个出口）
//
// 「不确定就锁住写」的理由：若未确认时仍可点发送，同一段正文会以**新 actionId** 再发一次
// ——后端按 actionId 去重挡不住它，等于把「不重发」的文案写在了一个可重发的按钮旁边。
//
// 锁写的判据是**锚本身**（`unresolved = anchor !== null`），不是回执种类：核对失败只是一次
// 「没读到」，它既不解除锁、也不能把出口块藏起来（R-1）。
import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useImperativeHandle,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
  type ReactNode,
  type Ref,
} from "react";
import { hash } from "fast-sha256";
import { OpenCodeArchiveReview } from "@/components/common/OpenCodeArchiveReview";
import { currentPairingEpoch, subscribePairingEpoch } from "./pairing-epoch";
import { createPortal } from "react-dom";
import { ChevronDown, ChevronRight, Plus, SlidersHorizontal } from "lucide-react";
import i18n from "@/i18n";
import ComposerPrimaryAction from "./ComposerPrimaryAction";
import { collapsedLabel, isProcessKind, type NativeProcessFold } from "./message-fold";
import OpenCodeQueuePreview, { QueuePreviewGroup } from "./OpenCodeQueuePreview";
import {
  ApiError,
  fetchFile,
  fileReadRejection,
  type FileReadRejection,
  currentConfirmedHostId,
  uploadAttachment,
  type FilePayload,
  type SessionMessage,
} from "./api";
import { formatBytes } from "./board-logic";
import { useMessageRenderers } from "./message-render";
import useOpenCodeNative from "./useOpenCodeNative";
import OpenCodeQuestionGroupCard from "./OpenCodeQuestionGroupCard";
import OpenCodeNativeQueue, {
  SHOW_OPENCODE_STEER_CONTROLS,
  resolveStoredControl,
  type OutboxPauseControl,
} from "./OpenCodeNativeQueue";
import { useAnchorCleanup, trackAnchorCleanup } from "./opencodeAnchorCleanup";
import { OpenCodeDeviceReview } from "./OpenCodeDeviceReview";
import { OpenCodeInboxReview } from "./OpenCodeInboxReview";
import { usePreviousDispatch } from "./opencodePreviousDispatch";
import { operationState } from "./opencodeOperationState";
import InteractiveCard, { toneTokens } from "./InteractiveCard";
import {
  ACTION_ANCHOR_CHANGED_EVENT,
  subscribeActionConclusions,
  ANCHOR_AUTO_REREAD_MS,
  addActionAnchor,
  hasUnresolvedAction,
  findUnresolvedAction,
  rememberActionBinding,
  readActionAnchors,
  removeActionAnchor,
  mergeServerActionAnchors,
  type OpenCodeActionAnchor,
  type OpenCodeRecoveryRow,
} from "./opencodeActionAnchors";
import { fetchOpenCodeSessionActions, type OpenCodeActionListEntry } from "./opencodeNativeApi";
import {
  abandonUnconfirmedOpenCodeAction,
  apiErrorConnectivityStages,
  clientMessageIdOf,
  enterOpenCodeNative,
  fetchFrozenOpenCodePendingCount,
  fetchNativeFormResult,
  fetchOpenCodeAgents,
  fetchOpenCodeView,
  isAbortError,
  isOpenCodeNoResponse,
  isConclusiveAction,
  isUserAbandoned,
  reviewRevokedArchive,
  isDefiniteRefusal,
  isRevisionStaleError,
  BINDING_DEAD_RESELECT_CODES,
  isOwnershipRefusalCode,
  nativeErrorCode,
  nativeErrorKey,
  newNativeActionId,
  NATIVE_ATTACHMENT_MAX_BYTES,
  OC_RESPONSE_INVALID_MARKER,
  confirmOpenCodeActionUnknown,
  previewOpenCodeCandidate,
  readConnectivityStages,
  readOpenCodeAction,
  returnOpenCodeRouteToLegacy,
  retryOpenCodeBindingKey,
  submitOpenCodeAction,
  OPENCODE_STOP_POST_TIMEOUT_MS,
  OPENCODE_VERIFY_TIMEOUT_MS,
  OPENCODE_RESELECT_POST_TIMEOUT_MS,
  readOpenCodeReselectReceipt,
  newOpenCodeCreateRequestId,
  unverifiableActionsOf,
  viewErrorRouteVersion,
  verifyOpenCodeAction,
  verifyOpenCodeActionWithTimeout,
  type ActionView,
  type ConnectivityStage,
  type DeliveryKind,
  type FormResultStatus,
  type InboxView,
  type MacosAdmissionEvidence,
  type NativeFileView,
  type NativeAgentView,
  type NativeFormResult,
  type PendingView,
  type PublicNativeView,
  type WindowsAdmissionEvidence,
} from "./opencodeNativeApi";

/** 恢复锚的 sessionStorage 键前缀：值**只有** actionId（绝不含正文/答案/令牌）。 */
const ANCHOR_PREFIX = "tuvis.opencodeNative.action.";

function anchorKey(sessionId: string, windowIdentity?: string): string {
  return windowIdentity
    ? `${ANCHOR_PREFIX}${sessionId}.window.${encodeURIComponent(windowIdentity)}`
    : `${ANCHOR_PREFIX}${sessionId}`;
}

/** 表单 id 的 sessionStorage 键前缀：值**只有** formId 数组（R5b：刷新后按 id 重读
 *  官方结果；**不存答案**——答案每次现读，不落任何持久存储）。 */
const FORM_IDS_PREFIX = "tuvis.opencodeNative.formIds.";

/** 最多记住多少个 formId（刷新恢复锚的容量上限；超出丢最旧的）。 */
const MAX_TRACKED_FORM_IDS = 10;

function formIdsKey(sessionId: string, binding: string, windowIdentity?: string): string {
  const bytes = new TextEncoder().encode(
    JSON.stringify(["tuvis.opencodeNative.formIds.v2", sessionId, windowIdentity ?? null, binding])
  );
  return (
    FORM_IDS_PREFIX +
    "v2." +
    Array.from(hash(bytes), (byte) => byte.toString(16).padStart(2, "0")).join("")
  );
}
function parseTrackedIds(raw: string | null): string[] {
  if (!raw) return [];
  try {
    const ids: unknown = JSON.parse(raw);
    return Array.isArray(ids)
      ? ids
          .filter(
            (id): id is string =>
              typeof id === "string" && id.length > 0 && id.length <= 512 && !/\s/.test(id)
          )
          .slice(-MAX_TRACKED_FORM_IDS)
      : [];
  } catch {
    return [];
  }
}

/** 仅查当前已知绑定的精确旧键，不扫描、不猜无归属缓存。 */
function readTrackedFormIds(sessionId: string, binding: string, windowIdentity?: string): string[] {
  try {
    const storage = globalThis.sessionStorage;
    const key = formIdsKey(sessionId, binding, windowIdentity);
    const ids = parseTrackedIds(storage.getItem(key));
    const oldKey = FORM_IDS_PREFIX + sessionId + "." + encodeURIComponent(binding);
    const old = storage.getItem(oldKey);
    if (old === null) return ids;
    const merged = [...new Set([...parseTrackedIds(old), ...ids])].slice(-MAX_TRACKED_FORM_IDS);
    // 表单 ID 只是只读提示。先清明文，即使写入配额不足也不保留令牌。
    storage.removeItem(oldKey);
    writeTrackedFormIds(sessionId, binding, merged, windowIdentity);
    return merged;
  } catch {
    return [];
  }
}
function writeTrackedFormIds(
  sessionId: string,
  binding: string,
  ids: string[],
  windowIdentity?: string
): void {
  try {
    globalThis.sessionStorage?.setItem(
      formIdsKey(sessionId, binding, windowIdentity),
      JSON.stringify(ids.slice(-MAX_TRACKED_FORM_IDS))
    );
  } catch {
    /* 缓存不可用时不改动作锚 */
  }
}

/** 一条表单结果的内存态：加载中 / 已读到 / 未读到（未读到时 id 保留，可再次尝试）。 */
type FormResultState =
  { kind: "loading" } | { kind: "ok"; result: NativeFormResult } | { kind: "error" };

/** 原生窗口的正文渲染参数（模块级常量：不随渲染新建，避免 renderers 每次重建）。 */
const NO_FILES: Set<string> = new Set();
const NOOP_OPEN_FILE = (_path: string): void => {};

function readWindowActionAnchors(
  sessionId: string,
  windowIdentity?: string
): OpenCodeActionAnchor[] {
  return readActionAnchors(sessionId).filter(
    (item) => !item.windowIdentity || item.windowIdentity === windowIdentity
  );
}

// 存储失败时仍跨组件重挂保留动作；整页刷新无法保留此内存副本。
const fallbackSendAnchors = new Map<string, string | null>();
const lastReadableSend = new Map<string, string>();
export function resetSendAnchorMemoryForTests(): void {
  if (import.meta.env.MODE === "test") {
    fallbackSendAnchors.clear();
    lastReadableSend.clear();
  }
}

/** 读取当前会话和窗口的恢复锚。 */
function readAnchor(sessionId: string, windowIdentity?: string): string | null {
  const key = anchorKey(sessionId, windowIdentity);
  if (fallbackSendAnchors.has(key)) return fallbackSendAnchors.get(key) ?? null;
  try {
    const value = globalThis.sessionStorage.getItem(key);
    if (value) lastReadableSend.set(key, value);
    else lastReadableSend.delete(key);
    return value;
  } catch {
    return lastReadableSend.get(key) ?? null;
  }
}

function writeAnchor(sessionId: string, actionId: string | null, windowIdentity?: string): boolean {
  const key = anchorKey(sessionId, windowIdentity);
  const prior = actionId === null ? readAnchor(sessionId, windowIdentity) : null;
  try {
    if (!globalThis.sessionStorage) throw new Error("sessionStorage unavailable");
    if (actionId === null) {
      if (prior && globalThis.sessionStorage.getItem(key) === prior)
        globalThis.sessionStorage.removeItem(key);
      if (prior && globalThis.sessionStorage.getItem(key) === prior) throw Error("cleanup failed");
    } else {
      globalThis.sessionStorage.setItem(key, actionId);
      if (globalThis.sessionStorage.getItem(key) !== actionId)
        throw new Error("anchor unavailable");
    }
    lastReadableSend.delete(key);
    if (actionId === null) fallbackSendAnchors.delete(key);
    else fallbackSendAnchors.set(key, actionId);
    return true;
  } catch {
    fallbackSendAnchors.set(key, actionId);
    if (prior)
      trackAnchorCleanup("send", sessionId, windowIdentity, prior, () => {
        try {
          if (sessionStorage.getItem(key) === prior) sessionStorage.removeItem(key);
          if (sessionStorage.getItem(key) !== prior)
            trackAnchorCleanup("send", sessionId, windowIdentity, prior);
        } catch {
          /* 保留原 ID 的清理提示，不碰新动作 */
        }
      });
    return false;
  }
}

/** POSIX shell 单引号；重连命令里有目录，路径可含空格/元字符。 */
function shellQuote(value: string): string {
  return `'${value.replace(/'/g, "'\\''")}'`;
}

/** Windows 只读取证摘要（脱敏、只读展示）。
 *
 *  **摘要不是写授权**：它只描述启动形态、服务拓扑、TUI/服务构建 SHA-256、规范化
 *  契约摘要、逐操作支持与桥/归属预检状态；正式写入仍由服务端逐操作准入、桥确认、
 *  claim 与同连接终验决定。后端不下发地址、路径、PID、口令或令牌。 */
function WindowsAdmissionEvidenceBlock({
  evidence,
  view,
  writeGateOpen,
  readFailed,
  agentReadFailed,
  variant = "windows",
}: {
  evidence: WindowsAdmissionEvidence;
  view: PublicNativeView;
  writeGateOpen: boolean;
  readFailed: boolean;
  agentReadFailed: boolean;
  variant?: "windows" | "physical_v2";
}) {
  // i18next 的类型只接受字面量键 + 强类型插值对象；动态键统一走这一个窄化入口。
  const label = i18n.t as unknown as (key: string, options?: Record<string, string>) => string;
  const unknown = label("mobile.openCodeNative.route.admissionEvidence.unknown");
  const yes = label("mobile.openCodeNative.route.admissionEvidence.yes");
  const no = label("mobile.openCodeNative.route.admissionEvidence.no");
  const launchForm =
    evidence.launchForm === "managed"
      ? label("mobile.openCodeNative.route.admissionEvidence.launchManaged")
      : evidence.launchForm === "explicit"
        ? label("mobile.openCodeNative.route.admissionEvidence.launchExplicit")
        : unknown;
  const topology =
    evidence.serviceTopology === "registered"
      ? label("mobile.openCodeNative.route.admissionEvidence.topologyRegistered")
      : evidence.serviceTopology === "independent"
        ? label("mobile.openCodeNative.route.admissionEvidence.topologyIndependent")
        : unknown;
  // 只显示受控原因，不回显旧服务器的原始诊断。
  const bridgeReason =
    evidence.bridgeReason && CONNECTIVITY_REASON_KEYS.has(evidence.bridgeReason)
      ? label(`mobile.openCodeNative.route.connectivity.reasons.${evidence.bridgeReason}`)
      : null;
  const bridge =
    evidence.bridge === "confirmed"
      ? label("mobile.openCodeNative.route.admissionEvidence.bridgeConfirmed")
      : evidence.bridge === "absent"
        ? label("mobile.openCodeNative.route.admissionEvidence.bridgeAbsent")
        : evidence.bridge === "failed"
          ? `${label("mobile.openCodeNative.route.admissionEvidence.bridgeFailed")}${
              bridgeReason ? ` (${bridgeReason})` : ""
            }`
          : unknown;
  const ownership =
    evidence.ownership === "verified"
      ? label("mobile.openCodeNative.route.admissionEvidence.ownershipVerified")
      : evidence.ownership === "unverified"
        ? label("mobile.openCodeNative.route.admissionEvidence.ownershipUnverified")
        : unknown;
  const consumer =
    evidence.generationReady === undefined
      ? unknown
      : evidence.generationReady === true
        ? label("mobile.openCodeNative.route.admissionEvidence.ready")
        : label("mobile.openCodeNative.route.admissionEvidence.notReady");
  const operations = evidence.operations ?? [];
  const readFailures: Record<string, string | null | undefined> = {
    read_messages: view.messagesUnavailable,
    read_agents: view.agentsUnavailable ?? (agentReadFailed ? "unavailable" : null),
    read_inbox: view.inboxUnavailable,
    read_pending: view.pendingUnavailable ?? view.formsUnavailable ?? view.permissionsUnavailable,
  };
  return (
    <div
      data-testid={
        variant === "physical_v2"
          ? "native-admission-evidence"
          : "native-windows-admission-evidence"
      }
      className="mt-1.5 border-t border-[var(--bd)] pt-1.5"
    >
      <p className="font-medium text-[var(--tx)]">
        {label(
          variant === "physical_v2"
            ? "mobile.openCodeNative.route.admissionEvidence.titlePhysical"
            : "mobile.openCodeNative.route.admissionEvidence.title"
        )}
      </p>
      <p className="mt-0.5 text-[var(--mut)]">
        {readFailed && (
          <strong className="block text-[var(--status-warn)]">
            {label("mobile.openCodeNative.route.admissionEvidence.previousReading")}
          </strong>
        )}
        {label("mobile.openCodeNative.route.admissionEvidence.notAuthorization")}
      </p>
      <p className="mt-0.5">
        {label("mobile.openCodeNative.route.admissionEvidence.launchForm", { form: launchForm })}
        {" · "}
        {label("mobile.openCodeNative.route.admissionEvidence.topology", { topology })}
      </p>
      <p className="mt-0.5">
        {label("mobile.openCodeNative.route.admissionEvidence.bridge", { status: bridge })}
        {" · "}
        {label("mobile.openCodeNative.route.admissionEvidence.ownership", { status: ownership })}
        {" · "}
        {label("mobile.openCodeNative.route.admissionEvidence.consumer", { state: consumer })}
      </p>
      <p className="mt-0.5 font-mono text-[10px] break-all text-[var(--mut)]">
        {label("mobile.openCodeNative.route.admissionEvidence.sha", {
          tui: evidence.tuiSha256 ?? unknown,
          service: evidence.serviceSha256 ?? unknown,
          contract: evidence.contractSha256 ?? unknown,
        })}
      </p>
      {operations.length > 0 && (
        <>
          <p className="mt-0.5">
            {label("mobile.openCodeNative.route.admissionEvidence.operations")}
          </p>
          <ul className="mt-0.5 space-y-0.5">
            {operations.map((operation) => {
              const decision = view.operationDecisions?.[operation.operation];
              const capability =
                view.capabilities[operation.operation as keyof typeof view.capabilities];
              const read = operation.operation.startsWith("read_");
              // routeReasonCode 也可仅表示纯文本 Send 的拒绝，不外推到独立操作。
              const shared = view.routeReasonCode === "OC_WINDOW_SCOPE_SHARED";
              const routeApplies = !read && (!writeGateOpen || operation.operation === "send");
              const reason =
                shared && !read
                  ? view.routeReasonCode
                  : (decision?.reasonCode ??
                    capability?.reasonCode ??
                    (routeApplies ? view.routeReasonCode : null));
              const unavailable = readFailures[operation.operation];
              const reasonKey =
                readFailed || unavailable
                  ? "mobile.openCodeNative.route.admissionEvidence.readUnavailable"
                  : nativeErrorKey(reason ?? null);
              const allowed =
                !readFailed &&
                !unavailable &&
                operation.allowed &&
                (decision
                  ? decision.compatibility === "supported" && decision.allowed
                  : capability?.allowed === true) &&
                (read ||
                  (evidence.generationReady === true &&
                    evidence.bridge === "confirmed" &&
                    evidence.ownership === "verified" &&
                    writeGateOpen &&
                    !(routeApplies && view.routeReasonCode)));
              return (
                <li
                  key={operation.operation}
                  data-testid={`native-admission-op-${operation.operation}`}
                >
                  {label("mobile.openCodeNative.route.admissionEvidence.operationRow", {
                    operation: operation.operation,
                    contract: operation.contractSupported ? yes : no,
                    admission: operation.admissionRecorded ? yes : no,
                    allowed: allowed ? yes : no,
                  })}
                  {!allowed && reasonKey && <> · {label(reasonKey)}</>}
                </li>
              );
            })}
          </ul>
        </>
      )}
    </div>
  );
}

/** R2-WP4：受控 S1–S8 连接诊断列表（严禁透传原始错误、PID、路径、令牌或正文）。 */
const CONNECTIVITY_REASON_KEYS = new Set<string>([
  "window_selection_required",
  "observer_missing",
  "window_not_found",
  "window_detached",
  "window_reloaded",
  "window_generation_mismatch",
  "managed",
  "explicit",
  "argv_unreadable",
  "standalone_unsupported",
  "launch_form_ambiguous",
  "peer_matched",
  "peer_matched_with_proxy_exempt",
  "proxy_forwards_to_opencode",
  "multi_opencode_peers",
  "unresolved_loopback_peer",
  "tcp_scan_incomplete",
  "no_loopback_connection",
  "no_opencode_peer",
  "generation_drifted",
  "service_not_registered",
  "service_dead",
  "info_mismatch",
  "endpoint_not_loopback",
  "bridge_confirmed",
  "bridge_not_started",
  "bridge_peer_absent",
  "consumer_not_ready",
  "bridge_v1_upgrade_required",
  "bridge_incarnation_retired",
  "bridge_disconnected",
  "bridge_session_rejected",
  "ready",
  "OC_BINDING_KEY_UNAVAILABLE",
  "contract_fetch_failed",
  "OC_CONTRACT_MISSING",
  "identity_revoked",
  "view_synced",
  "messages_partial",
  "sse_reconnecting",
  "view_rejected",
  "idle",
  "preflight_blocked",
  "same_conn_verify_failed",
  "d24_blocked",
  "claim_conflict",
  "queued_busy",
  "dispatching",
  "acknowledged",
  "settled",
  "unknown_archived",
  "local_outbox_applied",
  "agent_switched",
  "agent_configured",
  "interrupted",
  "upstream_sent_unconfirmed",
  "confirmed",
]);

function ConnectivityStagesBlock({ stages }: { stages: ConnectivityStage[] }) {
  const label = i18n.t as unknown as (key: string, options?: Record<string, string>) => string;
  const statusIcon = (status: ConnectivityStage["status"]) => {
    switch (status) {
      case "ok":
        return "✓";
      case "fail":
        return "✕";
      case "pending":
        return "…";
      case "idle":
        return "○";
      case "closed":
      case "skipped":
        return "–";
    }
  };
  const statusClass = (status: ConnectivityStage["status"]) => {
    switch (status) {
      case "ok":
        return "text-emerald-600 dark:text-emerald-400";
      case "fail":
        return "text-red-600 dark:text-red-400";
      case "pending":
        return "text-amber-600 dark:text-amber-400";
      case "idle":
      case "closed":
      case "skipped":
        return "text-[var(--mut)]";
    }
  };
  return (
    <div
      data-testid="native-connectivity-stages"
      className="mt-1.5 border-t border-[var(--bd)] pt-1.5"
    >
      <p className="font-medium text-[var(--tx)]">
        {label("mobile.openCodeNative.route.connectivity.title")}
      </p>
      <ul className="mt-1 space-y-0.5">
        {stages.map((stage) => {
          const reasonCode =
            stage.id === "S8" && stage.status === "idle" ? "idle" : (stage.reasonCode ?? null);
          const unconfirmed =
            stage.id === "S8" &&
            stage.status === "fail" &&
            reasonCode === "upstream_sent_unconfirmed";
          const visualStatus = unconfirmed ? "pending" : stage.status;
          const showReason = reasonCode !== null;
          const reasonKey =
            reasonCode !== null && CONNECTIVITY_REASON_KEYS.has(reasonCode)
              ? `mobile.openCodeNative.route.connectivity.reasons.${reasonCode}`
              : "mobile.openCodeNative.route.connectivity.reasons.unknown";
          return (
            <li
              key={stage.id}
              data-stage-id={stage.id}
              data-stage-status={stage.status}
              className="flex flex-wrap items-baseline gap-x-1.5 text-[11px]"
            >
              <span className="font-mono text-[var(--mut)]">{stage.id}</span>
              <span className="text-[var(--tx)]">
                {label(`mobile.openCodeNative.route.connectivity.stages.${stage.key}`)}
              </span>
              <span className={statusClass(visualStatus)}>
                {statusIcon(visualStatus)}{" "}
                {label(
                  `mobile.openCodeNative.route.connectivity.statuses.${unconfirmed ? "unconfirmed" : stage.status}`
                )}
              </span>
              {showReason && <span className="text-[var(--mut)]">· {label(reasonKey)}</span>}
            </li>
          );
        })}
      </ul>
    </div>
  );
}

/** macOS 归属与 Unix 服务桥只读取证摘要（脱敏：不含凭据、私有地址、PID 或原始请求）。 */
function MacosAdmissionEvidenceBlock({
  evidence,
  stale,
}: {
  evidence: MacosAdmissionEvidence;
  stale: boolean;
}) {
  const label = i18n.t as unknown as (key: string, options?: Record<string, string>) => string;
  const isBuildUnverified =
    evidence.verificationState === "unverified" ||
    evidence.reasonCode === "OC_GATE_SEMANTICS_UNPROVEN";
  const isLiveWindowFailed =
    evidence.verificationState === "failed" ||
    evidence.observerState === "failed" ||
    evidence.observerState === "reloaded" ||
    evidence.bridgeState === "conflict" ||
    evidence.reasonCode === "OC_BINDING_STALE";
  const observerLabel =
    evidence.observerState === "observed"
      ? label("mobile.openCodeNative.route.macAdmissionEvidence.observerObserved")
      : evidence.observerState === "observed_no_boot"
        ? label("mobile.openCodeNative.route.macAdmissionEvidence.observerNoBoot")
        : evidence.observerState === "unobserved"
          ? label("mobile.openCodeNative.route.macAdmissionEvidence.observerUnobserved")
          : evidence.observerState === "reloaded"
            ? label("mobile.openCodeNative.route.macAdmissionEvidence.observerReloaded")
            : evidence.observerState === "verified" || evidence.observerState === "ready"
              ? label("mobile.openCodeNative.route.admissionEvidence.ready")
              : evidence.observerState === "failed"
                ? label("mobile.openCodeNative.route.macAdmissionEvidence.liveWindowFailed")
                : label("mobile.openCodeNative.route.macAdmissionEvidence.stateUnknown");
  const verificationLabel = isBuildUnverified
    ? label("mobile.openCodeNative.route.macAdmissionEvidence.buildUnverified")
    : isLiveWindowFailed
      ? label("mobile.openCodeNative.route.macAdmissionEvidence.liveWindowFailed")
      : evidence.verificationState === "unexecuted"
        ? label("mobile.openCodeNative.route.macAdmissionEvidence.stateUnexecuted")
        : evidence.verificationState === "verified"
          ? label("mobile.openCodeNative.route.macAdmissionEvidence.stateVerified")
          : evidence.verificationState === "pending"
            ? label("mobile.openCodeNative.route.macAdmissionEvidence.statePending")
            : label("mobile.openCodeNative.route.macAdmissionEvidence.stateUnknown");
  const bridgeLabel =
    evidence.bridgeState === "connected"
      ? label("mobile.openCodeNative.route.macAdmissionEvidence.bridgeConnected")
      : evidence.bridgeState === "disconnected"
        ? label("mobile.openCodeNative.route.macAdmissionEvidence.bridgeDisconnected")
        : evidence.bridgeState === "error"
          ? label("mobile.openCodeNative.route.macAdmissionEvidence.bridgeError")
          : evidence.bridgeState === "conflict"
            ? label("mobile.openCodeNative.route.macAdmissionEvidence.bridgeConflict")
            : evidence.bridgeState === "unverified"
              ? label("mobile.openCodeNative.route.macAdmissionEvidence.bridgeUnverified")
              : evidence.bridgeState === "absent" || evidence.bridgeState === "unavailable"
                ? label("mobile.openCodeNative.route.macAdmissionEvidence.bridgeOnlyUnavailable")
                : evidence.bridgeState === "available" || evidence.bridgeState === "confirmed"
                  ? label("mobile.openCodeNative.route.macAdmissionEvidence.bridgeAvailable")
                  : label("mobile.openCodeNative.route.macAdmissionEvidence.stateUnknown");
  return (
    <div
      data-testid="native-macos-admission-evidence"
      className="mt-1.5 border-t border-[var(--bd)] pt-1.5"
    >
      <p className="font-medium text-[var(--tx)]">
        {label("mobile.openCodeNative.route.macAdmissionEvidence.title")}
      </p>
      <p className="mt-0.5 text-[var(--mut)]">
        {stale && (
          <strong className="block text-[var(--status-warn)]">
            {label("mobile.openCodeNative.route.admissionEvidence.previousReading")}
          </strong>
        )}
        {label("mobile.openCodeNative.route.macAdmissionEvidence.notAuthorization")}
      </p>
      <p className="mt-0.5">
        {label("mobile.openCodeNative.route.macAdmissionEvidence.observer", {
          state: observerLabel,
        })}
        {" · "}
        {evidence.h02Applicable
          ? label("mobile.openCodeNative.route.macAdmissionEvidence.h02Required")
          : label("mobile.openCodeNative.route.macAdmissionEvidence.h02NotApplicable")}
      </p>
      <p className="mt-0.5">
        {label("mobile.openCodeNative.route.macAdmissionEvidence.verification", {
          state: verificationLabel,
        })}
      </p>
      <p className="mt-0.5">
        {label("mobile.openCodeNative.route.macAdmissionEvidence.bridge", {
          state: bridgeLabel,
        })}
      </p>
    </div>
  );
}

/** 面板可复制的桌面重连命令：密码在桌面本机临时读取，不写入页面/数据库。 */
function desktopReconnectCommand(view: PublicNativeView): string {
  return [
    `OPENCODE_PASSWORD="$(python3 -c 'import json,os;print(json.load(open(os.path.expanduser("~/.local/state/opencode/service.json")))["password"])')"`,
    "opencode",
    "--server",
    shellQuote(view.serviceUrl ?? ""),
    "--session",
    shellQuote(view.sessionId),
    shellQuote(view.directory ?? ""),
  ].join(" ");
}

/** 受控码 → 用户文案。三级回落，**任何一级都不上屏机器串**：
 *  1) 已登记的受控码 → 本地化文案；
 *  2) 后端错误体的 `reason`（固定文案，可能已是中文）→ 原样展示；
 *  3) 都没有 → 通用句（不拼状态码、不拼 endpoint）。 */
function errorCopy(e: ApiError): string {
  if (e.status === null) return i18n.t("mobile.openCodeNative.errors.transportFailed");
  // P3-4c：SQLite 锁忙（503 `OC_READ_BUSY`）在 5 秒静默重试窗口耗尽后才到这里——
  // 专属可读文案，区分「暂时忙、已自动重试」与「连接/凭据失败」；写入口保持锁定。
  if (e.status === 503 && nativeErrorCode(e) === "OC_READ_BUSY")
    return i18n.t("mobile.openCodeNative.errors.readBusy");
  const key = nativeErrorKey(nativeErrorCode(e));
  if (key !== null) return i18n.t(key);
  const reason = e.data?.reason;
  if (typeof reason === "string" && reason.trim() !== "") return reason;
  return i18n.t("mobile.openCodeNative.errors.generic");
}

/** 发送回执（互斥槽：只保留最近一次用户动作的结论）。
 *  `unknownConfirmed`（patch3 D2）= 用户已显式确认「终态未知、不再等待」：不是「没发出」，
 *  只是本端停止等待、可重新选择目标。
 *  `acknowledged`（N4）= **已证受理**（精确 nativeId 命中）：与「结果未知」不同事实，
 *  不锁新发送；持久核对入口在锚列表的 send 行（回执槽只是最近一次的短注）。 */
type Receipt =
  | { kind: "queued" }
  | { kind: "acknowledged" }
  | { kind: "confirmed" }
  | { kind: "settled" }
  | {
      kind: "unknown";
      actionId: string;
      /** 服务端受控码（网络层异常为 null） */ code?: string | null;
    }
  | { kind: "notSent"; code: string | null }
  | { kind: "notAccepted"; code: string | null }
  /** G4 patch7：受控拒绝带原码（只用于选「下一步」出口——绑定死亡族挂重选入口；
   *  文案仍走 errorCopy 的本地化短语，机器串不上屏）。 */
  | { kind: "rejected"; text: string; code?: string | null }
  | { kind: "abandoned" }
  | { kind: "unknownConfirmed" }
  | { kind: "unknownClosed" };

/** 一次发送的冻结意图：正文 + **本次实际带上**的附件 id（M8：只清这些，
 *  发送在途新加的附件不属于本次意图，必须留下）。 */
interface SendIntent {
  draftRevision: number;
  attachmentIds: string[];
}

/** 审批点击后的本行结论（requestId → 回执）：即时反馈，权威结论仍看原生投影。
 *  `decision` 记录用户选择的那一项（once/always/reject）：仅用于回执文案
 *  （永久允许要如实说明「规则以 OpenCode 已保存规则回读为准」），不参与任何写判定。 */
type DecisionReceipt =
  | { kind: "submitted"; decision?: DecisionWord }
  | { kind: "settled"; decision?: DecisionWord }
  | {
      kind: "unknown";
      actionId: string;
      code: string | null;
      decision?: DecisionWord;
      accepted?: boolean;
    }
  | { kind: "rejected"; text: string; code?: string | null };

/** 允许的审批决定词：Phase 3 起三选项（once/always/reject）。是否真正渲染由
 *  后端 `pending.decisions` 与本窗逐操作能力共同决定（`always` 走独立的
 *  `permission_always`，后端只放行子集时只渲染放行项）。 */
const DECISION_WORDS = ["once", "always", "reject"] as const;
type DecisionWord = (typeof DECISION_WORDS)[number];
function canSavePermission(
  view: PublicNativeView,
  item: Extract<PendingView, { kind: "permission" }>
) {
  const patterns = item.savePatterns;
  return (
    view.permissionRulesKnown === true &&
    Array.isArray(patterns) &&
    patterns.length > 0 &&
    patterns.every((pattern) => typeof pattern === "string" && pattern.trim() !== "")
  );
}

/** 决定词 → 逐操作能力键：`always` 必须走 `permission_always`，不与 once/reject 共用
 *  放行（能力表缺键 = 未判定 = 不放行，与后端 `require_capability` 同口径）。 */
function decisionCapability(
  word: DecisionWord
): "permission_once" | "permission_always" | "permission_reject" {
  return word === "once"
    ? "permission_once"
    : word === "always"
      ? "permission_always"
      : "permission_reject";
}

/** 附件上传失败的**受控码**：只用于选本地化文案；后端原文/机器串绝不上屏。
 *  `upload_gate_refused` = 上传口被归属写门提前拒绝（H03：过门失败零本地落盘），
 *  实际文案按 {@link NativeAttachment.refusalCode} 映射门码专属短语。 */
type NativeAttachmentErrorCode =
  | "too_large"
  | "message_limit"
  | "upload_rejected"
  | "upload_network"
  | "upload_failed"
  | "upload_interrupted"
  | "upload_gate_refused";

/** 待发附件（原生路径）：`objectId` = 上传签发的不透明对象身份（原生路由优先
 *  提交它，后端按对象校验并原子消费）；`path` = 受控落盘绝对路径（旧主机/legacy
 *  兼容回退）。两者至少一个非空才算「上传成功可发送」。 */
interface NativeAttachment {
  id: string;
  name: string;
  status: "uploading" | "ready" | "failed";
  /** 旧主机/legacy 回退引用；原生路由带 objectId 时不作为提交值。 */
  path?: string;
  /** 本窗口本次上传签发的对象身份（仅本次上传与当前窗口有效，不跨窗/换代复用）。 */
  objectId?: string;
  /** 失败原因的受控码（预检超限/空回执/网络/服务端）：渲染本地化文案。 */
  errorCode?: NativeAttachmentErrorCode;
  /** 上传被写门拒绝时的**门受控码**（OC_GATE_* / OC_INSTANCE_*）：chip 据此映射专属文案。 */
  refusalCode?: string;
  /** 上传成功但本地排除规则未确认追加：如实展示，附件照常可用。 */
  excludeWarning?: string;
}

/** 受控码 → i18n 键：失败行与禁发提示共用同一套文案。 */
function attachmentErrorKey(code: NativeAttachmentErrorCode): string {
  switch (code) {
    case "message_limit":
      return "mobile.openCodeNative.composer.attachmentFileLimit";
    case "too_large":
      return "mobile.openCodeNative.composer.attachmentTooLarge";
    case "upload_rejected":
      return "mobile.openCodeNative.composer.attachmentUploadRejected";
    case "upload_network":
      return "mobile.openCodeNative.composer.attachmentUploadNetwork";
    case "upload_failed":
      return "mobile.openCodeNative.composer.attachmentUploadFailed";
    case "upload_interrupted":
      return "mobile.openCodeNative.composer.attachmentUploadInterrupted";
    case "upload_gate_refused":
      // 门拒绝的实际文案来自 refusalCode 的映射（nativeErrorKey → 门码专属短语）；
      // 这一项只作穷尽性兜底，正常路径不会取到。
      return "mobile.openCodeNative.composer.attachmentUploadFailed";
  }
}

/** 上传异常 → 失败分类（+ 门拒绝时的门受控码）。消息只做**分类**，原文永不渲染。
 *  `status === null` = 传输层异常（XHR onerror / abort）；`too_large` 沿用既有上限文案。
 *  H03 上传口过门 = 提前失败：XHR 非 2xx 的受控码落在 ApiError.message（错误体不进
 *  `data`），形如受控码且属「确定零写出」的 message 视为门拒绝——chip 呈现门拒绝原因，
 *  不冒充「服务端未接受」。 */
function attachmentFailure(e: unknown): {
  code: NativeAttachmentErrorCode;
  refusalCode?: string;
} {
  if (!(e instanceof ApiError) || e.status === null) return { code: "upload_network" };
  if (e.message === "too_large") return { code: "too_large" };
  if (/^OC_[A-Z0-9_]+$/.test(e.message) && isDefiniteRefusal(e.message))
    return { code: "upload_gate_refused", refusalCode: e.message };
  return { code: "upload_failed" };
}

/** 面板「退回旧输入区」的原因（评审 Blocker 1）：认领被拒或不可恢复错误。 */
export interface NativeDeclineInfo {
  /** 受控码：`legacy_pending`（认领被旧队列挡住）或 `OC_*` 不可恢复码；null = 无 */
  code: string | null;
  /** 后端给的固定文案（若有） */
  reason: string | null;
}

/** B1（重开 TUI 窗口的只读恢复态）会话级上下文：SessionDetail 提供，面板跨
 *  MessageComposer（中间层不需改动）消费。默认上下文 = 非 detached、无回调，
 *  既有调用方完全不变。 */
export interface OpenCodeWindowDetachedContextValue {
  windowDetached: boolean;
  windowReadEpoch?: number;
  /** 只报告已提交的原窗文件读状态；旧正文可保留，但不能续用旧链接。 */
  fileRejected?: boolean;
  onFileRejected?: (reason: FileReadRejection) => void;
  onFileReadBlocked?: (blocked: boolean) => void;
  fileBody?: {
    view: PublicNativeView;
    render: (message: SessionMessage, id?: string) => ReactNode;
  };
  /** 只向当前详情暴露已挂载原窗的只读入口，卸载时由 React 清除。 */
  manualRefreshRef?: Ref<() => void>;
  /** 逐窗重选成功后通知上层：用「同 id + 新 windowIdentity」的 live 行替换 selected。 */
  onWindowIdentityChanged?: (newWindowIdentity: string) => void;
}
export const OpenCodeWindowDetachedContext = createContext<OpenCodeWindowDetachedContextValue>({
  windowDetached: false,
});

export interface OpenCodeNativePanelProps {
  expectedHostId?: string;
  windowIdentity?: string;
  /** 显式透传入口（默认 false）：与 Context 取或，便于不经 SessionDetail 的直挂调用方。 */
  windowDetached?: boolean;
  /** 逐窗重选成功后回调（与 Context 取先有者）。 */
  onWindowIdentityChanged?: (newWindowIdentity: string) => void;
  sessionId: string;
  /** 未确认动作自动只读核对的延迟（默认 15s；测试/嵌入方可缩短）。 */
  autoVerifyDelayMs?: number;
  initialReadActionList?: boolean;
  initialReselect?: boolean;
  initialConfirmUnknown?: boolean;
  initialBindingToken?: string | null;
  initialRouteVersion?: number;
  conversationTarget?: HTMLElement | null;
  onSnapshot?: (view: PublicNativeView) => void;
  showConversation?: boolean;
  processFold?: NativeProcessFold;
  /** 本地「上传附件」偏好开关（默认 true，便于独立调用方/测试）。
   *  关闭时仅禁止继续添加新附件，不取消在途上传、不删除已选附件。 */
  attachmentsEnabled?: boolean;
  /** 后端下发的路由说明（send-info 的 interactionRouteReason，终端侧原文，不翻译） */
  routeReason?: string | null;
  allowLegacy?: boolean;
  /** 交回旧路径成功后通知上层重拉 send-info（路由翻转的真实来源仍是服务端）。
   *  `abandoned` = 本次显式 force 作废的「代际已不可核对」动作条数（普通交回为 0）。 */
  onRouteChanged?: (info: {
    abandoned: number;
    bindingToken: string;
    routeVersion: number;
  }) => void;
  /** **候选路由被拒**（`GET /opencode/view` 返回 `route:"legacy"`，或不可恢复错误）：
   *  上层必须立刻退回旧输入区，并只展示一次原因。新回调，不改变旧调用方行为
   *  （未传 = 保持面板 + 现有错误/重试 UI）。 */
  onDeclined?: (info: NativeDeclineInfo) => void;
}

/** **不可恢复**的受控码：这些错误说明该会话不可能进入原生（平台/工具/会话不存在），
 *  面板应直接退回旧输入区。传输类/超时类**不在**此列——那些只是「这次没读到」，
 *  留在面板里重试即可（把网络抖动当成「不能原生」会让 UI 反复闪回旧输入区）。 */
const NON_RECOVERABLE_CODES: ReadonlySet<string> = new Set([
  "OC_PLATFORM_UNVERIFIED",
  "not_opencode",
  "no_session",
]);

/** 附件草稿与上传预算的跨重挂存储（按绑定 / 按会话两个键）。
 *
 * 为什么必须放在模块级：split ↔ 正文 ↔ 全屏 的切换会**卸载重建**面板，
 * 组件内 `useRef` 会随之丢失，导致「切一下布局附件就没了」（rebase 回归发现）。
 * 只存本端上传结果与预算计数，不含正文/凭据。 */
const attachmentDraftsStore = new Map<
  string,
  { items: NativeAttachment[]; budget: Map<string, number> }
>();

/** 测试隔离：模块级存储在用例之间必须清空，否则上一个用例的附件会串到下一个。
 *  生产运行不得调用（与 `resetActionAnchorMemoryForTests` 同款纪律）。 */
export function resetAttachmentDraftsForTests(): void {
  if (import.meta.env.MODE !== "test") return;
  attachmentDraftsStore.clear();
}

/** 逐窗正文只看本次 /view 的读结果。旧版缺省逐操作字段时仍以完整投影为准。 */
function windowMessageNotice(view: PublicNativeView, readFailed: boolean): string | null {
  const decision = view.operationDecisions?.read_messages;
  const evidence = view.admissionEvidence ?? view.windowsAdmissionEvidence;
  const operation = evidence?.operations?.find((item) => item.operation === "read_messages");
  if (
    readFailed ||
    view.messagesUnavailable != null ||
    view.capabilities.read_messages?.allowed === false ||
    (decision && (decision.compatibility !== "supported" || !decision.allowed)) ||
    operation?.allowed === false ||
    operation?.contractSupported === false
  ) {
    return i18n.t("mobile.openCodeNative.messages.windowUnavailable");
  }
  if (view.partialReason === "OC_RESPONSE_TOO_LARGE") {
    return i18n.t("mobile.openCodeNative.messages.windowOversize");
  }
  return view.complete === true && view.partialReason == null
    ? null
    : i18n.t("mobile.openCodeNative.messages.windowPartial");
}

export default function OpenCodeNativePanel(props: OpenCodeNativePanelProps) {
  return (
    <QueuePreviewGroup>
      <OpenCodeNativePanelBody {...props} />
    </QueuePreviewGroup>
  );
}

function OpenCodeNativePanelBody({
  sessionId,
  expectedHostId,
  windowIdentity,
  windowDetached: windowDetachedProp = false,
  onWindowIdentityChanged: onWindowIdentityChangedProp,
  initialReadActionList,
  initialReselect,
  initialConfirmUnknown,
  initialBindingToken,
  initialRouteVersion,
  conversationTarget,
  onSnapshot,
  showConversation = true,
  processFold,
  attachmentsEnabled = true,
  routeReason = null,
  allowLegacy = true,
  autoVerifyDelayMs = 15_000,
  onRouteChanged,
  onDeclined,
}: OpenCodeNativePanelProps) {
  const [initialHost] = useState(() => currentConfirmedHostId());
  const frozenHostId = expectedHostId ?? initialHost;
  const detachedContext = useContext(OpenCodeWindowDetachedContext);
  const windowDetached = windowDetachedProp || detachedContext.windowDetached;
  const windowReadEpoch = detachedContext.windowReadEpoch ?? 0;
  const onWindowIdentityChanged =
    onWindowIdentityChangedProp ?? detachedContext.onWindowIdentityChanged;
  const {
    view,
    staleWindowRead,
    diagnosticFailure,
    fileBindingInvalidated,
    viewPairingEpoch,
    error,
    readFailed,
    refresh,
    refreshPreviousDispatch,
    dispatchRefreshPending,
    reselect,
  } = useOpenCodeNative(
    sessionId,
    true,
    onSnapshot,
    initialBindingToken,
    initialRouteVersion,
    windowIdentity,
    windowDetached,
    windowReadEpoch
  );
  const readBinding = view?.sessionId === sessionId ? view.bindingToken : null;
  const pairingEpoch = useSyncExternalStore(subscribePairingEpoch, currentPairingEpoch);
  // 原读仍供展示、取稿和核对。失联、复联前的旧请求或上次配对的投影均不能授权新写。
  const staleView = Boolean(
    staleWindowRead || (viewPairingEpoch !== undefined && viewPairingEpoch !== pairingEpoch)
  );
  const windowWriteBlocked = windowDetached || staleView;
  const staleEmpty = !!windowIdentity?.trim() && staleView && view?.messages.length === 0;
  const messageNotice =
    windowIdentity?.trim() && view
      ? windowMessageNotice(view, readFailed || windowDetached || staleEmpty)
      : null;

  const readBindingRef = useRef(readBinding);
  const currentObjectRevRef = useRef<string | null>(view?.objectRevision ?? null);
  const readRouteVersion = view?.sessionId === sessionId ? view.routeVersion : undefined;
  const sessionIdRef = useRef(sessionId);
  const windowIdentityRef = useRef(windowIdentity);
  const viewRef = useRef<PublicNativeView | null>(view);
  // 影子 ref 一律在提交后同步（react-hooks/refs：渲染期禁写 ref）；消费方全部位于
  // effect / 事件回调（提交后时点），同步时点后移不改变其读取语义。
  useEffect(() => {
    readBindingRef.current = readBinding;
    currentObjectRevRef.current = view?.objectRevision ?? null;
    sessionIdRef.current = sessionId;
    windowIdentityRef.current = windowIdentity;
    viewRef.current = view;
  });
  /** 退回旧输入区只报一次：认领被拒（`route:"legacy"`）或不可恢复错误。 */
  const declinedRef = useRef(false);
  useEffect(() => {
    if (declinedRef.current) return;
    if (view !== null) {
      if (view.route !== "legacy" || view.routeReasonCode === "OC_INSTANCE_OWNERSHIP_UNVERIFIED")
        return;
      declinedRef.current = true;
      onDeclined?.({ code: view.routeReasonCode ?? null, reason: null });
      return;
    }
    if (error === null) return;
    const code = nativeErrorCode(error);
    if (code === null || !NON_RECOVERABLE_CODES.has(code)) return;
    declinedRef.current = true;
    onDeclined?.({ code, reason: errorCopy(error) });
  }, [view, error, onDeclined]);
  const [draft, setDraft] = useState("");
  const draftRevision = useRef(0);
  // 同一帧多次选文件也同步占预算；移除或确认发送后才释放。
  const attachmentBudget = useRef(new Map<string, number>());
  const attachmentControllers = useRef(new Map<string, AbortController>());
  const attachmentEpoch = useRef(0);
  const [attachments, setAttachments] = useState<NativeAttachment[]>([]);
  const attachmentSnapshot = useRef(attachments);
  useEffect(() => {
    attachmentSnapshot.current = attachments;
  });
  const attachmentDrafts = useRef(
    new Map<string, { items: NativeAttachment[]; budget: Map<string, number> }>()
  );
  const [sending, setSending] = useState(false);
  /** 本地派发暂停态（权威源 = outbox 快照，由 OpenCodeNativeQueue 上报）。
   *  暂停期间可暂存本地消息。 */
  const [outboxPaused, setOutboxPaused] = useState(false);
  const { retryCleanup, sendCleanupPending } = useAnchorCleanup(sessionId, windowIdentity);
  const [activeControl, setActiveControl] = useState<string | null>(null);
  const [archiveRefresh, setArchiveRefresh] = useState(0);
  const [outboxControl, setOutboxControl] = useState<OutboxPauseControl | null>(null);
  const [stopping, setStopping] = useState(false);
  type StopReceipt =
    | { kind: "interrupted" }
    | { kind: "idle" }
    /** `reasonCode` 只在受控未知时带上（round_changed / readback_failed）：
     *  文案据此说明「已发出，但原回合状态需核对」，不渲染成失败。 */
    | { kind: "unknown"; reasonCode?: string | null }
    | { kind: "error"; reason: string }
    /** H09 parked O2：核对收敛 not_sent 后回执槽同步「已核对：未发出」短注
     *  （消除「停止失败」与锚行「不会重发」并存的初读矛盾）。 */
    | { kind: "verifiedNotSent" };
  const [stopReceipt, setStopReceipt] = useState<StopReceipt | null>(null);
  const stopReceiptRef = useRef<StopReceipt | null>(null);
  const stopActionEpochRef = useRef(0);
  const stopReceiptActionRef = useRef<string | null>(null);
  const stopReceiptObjectRevRef = useRef<string | null>(null);
  const clearStopReceipt = useCallback(() => {
    stopReceiptActionRef.current = null;
    stopReceiptObjectRevRef.current = null;
    stopReceiptRef.current = null;
    setStopReceipt(null);
  }, []);
  const setStopReceiptWithRev = useCallback((next: StopReceipt, objectRev: string | null) => {
    stopReceiptObjectRevRef.current = objectRev;
    stopReceiptRef.current = next;
    setStopReceipt(next);
  }, []);
  // 当停止回执已落地，且会话在新的 objectRevision 下进入 running 回合、同时已无未解决 stop 锚时，
  // 清理上一回合残留的停止回执提示。
  useEffect(() => {
    if (stopReceipt === null) return;
    if (view?.runtimeState !== "running") return;
    const currentRev = view.objectRevision ?? null;
    if (!currentRev || currentRev === stopReceiptObjectRevRef.current) return;
    if (
      hasUnresolvedAction(
        sessionId,
        "stop",
        sessionId,
        readBinding ?? view.bindingToken,
        windowIdentity
      )
    )
      return;
    clearStopReceipt();
  }, [
    clearStopReceipt,
    readBinding,
    sessionId,
    stopReceipt,
    view?.bindingToken,
    view?.objectRevision,
    view?.runtimeState,
    windowIdentity,
  ]);
  const stoppingRef = useRef(false);
  const [agentRead, setAgentRead] = useState<{ scope: string; value: NativeAgentView } | null>(
    null
  );
  const [agentChoice, setAgentChoice] = useState("");
  const agentCurrentRef = useRef<string | null>(null);
  const agentFetchSeqRef = useRef(0);
  const agentActionEpochRef = useRef(0);
  const pendingAgentSwitchReadRef = useRef<{
    binding: string;
    epoch: number;
    target: string;
  } | null>(null);
  const [reconnectCopied, setReconnectCopied] = useState(false);
  const [reselecting, setReselecting] = useState(false);
  const reselectingRef = useRef(false);
  const returningRef = useRef(false);
  const forceBindingRef = useRef<string | null>(null);
  const forceVersionRef = useRef<number | null>(null);
  const forceActionIdsRef = useRef<string[] | null>(null);
  const [reselectError, setReselectError] = useState(false);
  const [reselectSuperseded, setReselectSuperseded] = useState(false);
  const [reselectUnconfirmed, setReselectUnconfirmed] = useState(false);
  /** J5：重选链超时后的三态呈现（已提交=正式目标 / 未提交=明确重试前提 / 暂未知）。 */
  const [reselectNotCommitted, setReselectNotCommitted] = useState(false);
  /** B1（只读恢复态）：原窗关闭后用户点了「重新选择窗口」才拉候选；预览失败
   *  （含多窗 409）只显示提示、不自动选、不重试。恢复态全程旧锚/旧内容保持原
   *  windowIdentity 命名空间，绝不与新窗混用。 */
  const [detachedReselectError, setDetachedReselectError] = useState(false);
  /** 最近一次预览确认的候选（丢回执恢复用）：结果未知时据此做只读路由核对。 */
  const lastCandidateRef = useRef<{
    sessionId: string;
    bindingToken: string;
    requestId: string;
    windowIdentity?: string;
  } | null>(null);
  const reselectCheckRef = useRef<string | null>(null);
  useImperativeHandle(
    detachedContext.manualRefreshRef,
    () => () => {
      // 失联或重选在途时不挂起刷新，避免在重选结束后补读另一个目标。
      if (windowDetached || reselectingRef.current || reselectCheckRef.current !== null) return;
      refresh();
    },
    [windowDetached, refresh]
  );
  const [agentSwitching, setAgentSwitching] = useState(false);
  const [agentNotice, setAgentNotice] = useState<string | null>(null);
  const [agentError, setAgentError] = useState(false);
  /** 模式切换的**受控未知**（unconfirmed/result_unproven，或应答无法证实已生效的
   *  readback_failed）：请求已发出、结果待下一回合确认——如实呈现，绝不渲染成
   *  「已切换」或「失败」（P3-1d）。 */
  const [agentPendingProof, setAgentPendingProof] = useState<
    "result_unproven" | "readback_failed" | null
  >(null);
  /** 切换已定案、但随后读当前模式失败：只提示「重新读取」，不冒充切换失败。 */
  const [agentReadStale, setAgentReadStale] = useState(false);
  const [receipt, setReceipt] = useState<Receipt | null>(null);
  const [verifying, setVerifying] = useState(false);
  const [retractingId, setRetractingId] = useState<string | null>(null);
  /** 原项被同 ID 新行替换时，不继承旧行回读；原动作收口也只能清理自己的提示。 */
  const [retractNotes, setRetractNotes] = useState<
    Record<
      string,
      {
        actionId: string;
        revision?: string | null;
        kind: "stillThere" | "storageUnavailable" | "reviewAbandoned";
      }
    >
  >({});
  const retireAbandonedNotice = useCallback((itemId: string, nextId: string) => {
    setRetractNotes((previous) => {
      const note = previous[itemId];
      if (note?.kind !== "reviewAbandoned" || note.actionId === nextId) return previous;
      const next = { ...previous };
      delete next[itemId];
      return next;
    });
  }, []);
  const [reEditNotice, setReEditNotice] = useState<
    string | { actionId: string; text: string } | null
  >(null);
  /** 审批结论（requestId → 回执）：点击即提交，本行随即显示如实结果。 */
  const [decisionNotes, setDecisionNotes] = useState<Record<string, DecisionReceipt>>({});
  /** 审批在途（requestId → 正在发的决定词）：单飞 + 按钮禁用。 */
  const [deciding, setDeciding] = useState<Record<string, DecisionWord>>({});
  /** 审批只读核对在途（requestId）：单飞，避免连点产生一串只读请求。 */
  const [decisionVerifying, setDecisionVerifying] = useState<string | null>(null);
  const [returning, setReturning] = useState(false);
  const [returnError, setReturnError] = useState<string | null>(null);
  /** 待用户确认的强制交回：后端报告的「代际已不可核对」动作条数（0/null = 无）。 */
  const [forceOffer, setForceOffer] = useState<number | null>(null);
  /** 核对失败时拿到的**受控码**（**与回执槽分开存**）：核对失败不是一次「动作结论」，
   *  它只是「这次核对没读到」——回执槽与锚都不该因此改变（R-1）。
   *  存码而不是存文案：发送语义的错误句（如「本次未写出」）绝不能拿来当核对失败的标题。 */
  const [verifyErrorCode, setVerifyErrorCode] = useState<string | null>(null);
  const [verifyFailed, setVerifyFailed] = useState(false);
  /** 核对 404：只说明「当前没查到」（首次派发仍可能在 reserve 之前）。它**不是**
   *  零写出结论——锚、发送锁与 Unknown 一律保留，只能再核对或明确放弃。 */
  const [verifyMissing, setVerifyMissing] = useState(false);
  const [showMessages, setShowMessages] = useState(false);
  const messageBodyVisible = showConversation && (showMessages || !!conversationTarget);
  /** R3：连接详情按需展开（路由公告/服务标识/重连命令/兼容与能力详情都收在这里）。
   *  正常态默认收起；展开状态是纯本地 UI 状态，不随视图刷新翻转。 */
  const [connectionDetailsOpen, setConnectionDetailsOpen] = useState(false);
  // POST 只临时补充发起时的读面。新读面、切窗/复联或下一次提交均淘汰在途旧回包。
  const currentFailure =
    diagnosticFailure?.pairingEpoch === pairingEpoch ? diagnosticFailure : null;
  const connectivityBase = useMemo(
    () => ({
      sessionId,
      windowIdentity,
      readBinding,
      view,
      currentFailure,
      staleView,
      windowDetached,
      windowReadEpoch,
      pairingEpoch,
    }),
    [
      sessionId,
      windowIdentity,
      readBinding,
      view,
      currentFailure,
      staleView,
      windowDetached,
      windowReadEpoch,
      pairingEpoch,
    ]
  );
  const currentConnectivityBase = useRef(connectivityBase);
  useLayoutEffect(() => {
    currentConnectivityBase.current = connectivityBase;
  }, [connectivityBase]);
  const connectivitySequence = useRef(0);
  const [actionConnectivity, setActionConnectivity] = useState<{
    base: typeof connectivityBase;
    s8: ConnectivityStage | null;
  } | null>(null);
  const beginActionConnectivity = useCallback(() => {
    if (currentConnectivityBase.current !== connectivityBase) return () => {};
    const sequence = ++connectivitySequence.current;
    // 物理 POST 成功只返回 ActionView。新提交后撤下旧结果，等服务器提供本次阶段。
    setActionConnectivity({ base: connectivityBase, s8: null });
    return (rawStages: unknown) => {
      if (
        sequence !== connectivitySequence.current ||
        currentConnectivityBase.current !== connectivityBase
      )
        return;
      const stages = readConnectivityStages(rawStages);
      const s8 = stages.find((stage) => stage.id === "S8");
      if (s8) setActionConnectivity({ base: connectivityBase, s8 });
    };
  }, [connectivityBase]);
  /** 原生 inbox（排队/插队待消费项）**默认展开**：用户要求队列项默认以一行可见，
   *  不再藏在折叠入口后；展开状态仍纯本地。 */
  const [inboxOpen, setInboxOpen] = useState(true);
  const fileReadBlocked =
    fileBindingInvalidated ||
    windowWriteBlocked ||
    reselecting ||
    reselectUnconfirmed ||
    reselectSuperseded ||
    (windowIdentity !== undefined && !windowIdentity.trim());
  const reportFileReadBlocked = detachedContext.onFileReadBlocked;
  useLayoutEffect(() => {
    reportFileReadBlocked?.(fileReadBlocked);
  }, [reportFileReadBlocked, fileReadBlocked]);
  const attachmentOwner = JSON.stringify([
    pairingEpoch,
    frozenHostId,
    sessionId,
    windowIdentity,
    windowReadEpoch,
    readBinding,
  ]);
  /** R5c：正在预览的原生附件（只含后端下发的受控 previewPath；无它不显示按钮）。 */
  const [attachmentPreview, setAttachmentPreview] = useState<{
    owner: string;
    name: string;
    path: string;
  } | null>(null);
  const attachmentCurrent =
    !detachedContext.fileRejected &&
    !fileReadBlocked &&
    attachmentPreview?.owner === attachmentOwner;
  useLayoutEffect(() => {
    if (!attachmentCurrent) setAttachmentPreview(null);
  }, [attachmentCurrent]);
  /** 上次未收敛的动作锚（sessionStorage 恢复）：只用来给「核对」入口 */
  const [anchor, setAnchor] = useState<string | null>(() => readAnchor(sessionId, windowIdentity));
  /** answer/decide 的恢复锚（G3）：与 `pending` 卡片生命周期解耦的「未确认动作」区。
   *  `sessionId` 随行存一份：换会话的首帧就不显示上一会话的行（不等 effect）。 */
  const [anchorRows, setAnchorRows] = useState<{
    sessionId: string;
    rows: OpenCodeRecoveryRow[];
  }>(() => ({ sessionId, rows: [] }));
  /** 每行的核对提示（"failed" = 超时/网络失败；"notFound" = 当前没查到，结果仍未确认；
   *  "unconfirmed" = 核对读到了但结论仍未确认——后两者都保留行，绝不折成零写出）。
   *  `code` 只用于把受控原因映射成本地化说明；未知码用通用句，不上屏机器串。 */
  const [anchorChecks, setAnchorChecks] = useState<
    Record<string, { kind: "failed" | "notFound" | "unconfirmed"; code: string | null }>
  >({});
  // 无窗旧入口补出的本人原窗阻挡行不在当前清单中，只按本页手动核对原 ID 的结果显示。
  const [originalWindowChecks, setOriginalWindowChecks] = useState<
    ReadonlyMap<string, { windowIdentity: string; state: string }>
  >(() => new Map());
  /** 用户显式「关闭提醒」的行（仅收起本组件 UI，不改账本、不重发、不绕过安全约束）。
   *  新一次核对开始时清除：提醒可重新出现。 */
  const [dismissedAnchorChecks, setDismissedAnchorChecks] = useState<ReadonlySet<string>>(
    () => new Set()
  );
  /** 「核对结果」的一次性反馈（成功=结果已确认）：自动淡出，不常驻。 */
  const [anchorVerifyNotice, setAnchorVerifyNotice] = useState<{ text: string } | null>(null);
  // 无窗页只按本人原号互斥。同步闸覆盖同一帧，副本让不同原号的忙态独立可见。
  const originalBusyRef = useRef(new Map<string, "verify" | "abandon">());
  const [originalBusy, setOriginalBusy] = useState<ReadonlyMap<string, "verify" | "abandon">>(
    () => new Map()
  );
  const updateOriginalBusy = useCallback((id: string, kind?: "verify" | "abandon") => {
    if (kind) originalBusyRef.current.set(id, kind);
    else originalBusyRef.current.delete(id);
    setOriginalBusy(new Map(originalBusyRef.current));
  }, []);
  const [abandonAnchorBusy, setAbandonAnchorBusy] = useState<string | null>(null);
  const [abandonAnchorError, setAbandonAnchorError] = useState<{
    actionId: string;
    text: string;
  } | null>(null);
  /** 恢复锚核对在途（actionId）：单飞 + 按钮禁用。 */
  const [anchorVerifying, setAnchorVerifying] = useState<string | null>(null);
  /** M3（P1-c）：已受理（send 行）的**死代际呈现面**（actionId 集合）。
   *  来源只有账本宣告（`ActionView.runtimeDead === true`：登记文件 + 进程事实无法
   *  证明「行代际 = 当前活代际」）——读不到（404/网络失败）与字段缺席（未判定）
   *  都**不**进入本集合：出口只在死亡可证时在场，权威闸仍在 confirm-unknown 端点。 */
  const [deadActionIds, setDeadActionIds] = useState<ReadonlySet<string>>(() => new Set());
  useEffect(() => {
    if (anchorVerifyNotice === null) return;
    const timer = setTimeout(() => setAnchorVerifyNotice(null), 4_000);
    return () => clearTimeout(timer);
  }, [anchorVerifyNotice]);
  const fileInputRef = useRef<HTMLInputElement>(null);
  /** 底部输入框（重新编辑回填后聚焦用）。 */
  const nativeInputRef = useRef<HTMLTextAreaElement | null>(null);
  /** 发送代际：迟到的回执不得覆盖新动作的槽位/清掉新草稿 */
  const sendEpochRef = useRef(0);
  const sendBindingEpochRef = useRef(0);
  /** 仅在本页发起时记录发送目标；恢复自存储的锚按未知目标保守处理。 */
  const sendAnchorBindingRef = useRef<string | null>(null);
  /** 发送在途闸（**ref 而非 state**）：同一渲染帧内的连点两次都进 handleSend 时，
   *  state 闭包里的 `sending` 仍是旧值——ref 同步写，第二次必然被挡下。 */
  const sendingRef = useRef(false);
  /** 在途投递的中止器（输入区就地停止键）：只中止**本端等待**，不改写服务端已发生的事实。
   *  中止后按「结果未确认」处理（保留恢复锚与发送锁，绝不宣称零写出）。 */
  const sendAbortRef = useRef<AbortController | null>(null);
  /** 核对 / 撤回同款同步在途闸（M9/M10）：一帧内两次点击不得发出两个请求 */
  const verifyingRef = useRef(false);
  const retractingRef = useRef(false);
  const retractEpochRef = useRef(0);
  const agentSwitchingRef = useRef(false);
  /** 审批：同一待决项一次只发一个决定（ref 同步闸），迟到回执按序号作废。 */
  const decidingRef = useRef<Set<string>>(new Set());
  const decisionSeqRef = useRef(0);
  const decisionSeqByItemRef = useRef<Record<string, number>>({});
  const decisionVerifyingRef = useRef<Set<string>>(new Set());
  /** 审批的代际（换会话 +1）：只读核对的迟到结果按它作废。 */
  const decisionEpochRef = useRef(0);
  /** 恢复锚：单飞闸（actionId 集合）、重读代际、会话代际（迟到核对不落到新会话）。 */
  const anchorVerifyingRef = useRef<Set<string>>(new Set());
  /** 自动核对每个动作只做一次；手动核对也写入，避免 15s 定时器重复核对。 */
  const autoVerifyDoneRef = useRef<Set<string>>(new Set());
  /** actionId → 15s 自动核对计时器（关闭提醒/收敛/换会话时取消）。
   *  计时器登记时同时冻结创建它的 clear 函数：测试会在真实/假定时器之间切换，
   *  用切换后的全局 clearTimeout 清不掉另一种计时器，会留下跨用例的迟到核对。 */
  const autoVerifyTimersRef = useRef<
    Map<string, { handle: number; clear: (handle: number) => void }>
  >(new Map());
  const anchorEpochRef = useRef(0);
  const anchorSessionEpochRef = useRef(0);
  const actionListSuccessEpochRef = useRef(0);
  /** J2（无本地锚发现）：服务端按会话的动作清单缓存（syncActionAnchors 合并去重；
   *  fetch 失败→空数组诚实退化，核对入口不因此消失）。**按会话隔离 + 代际先验**
   *  （用户复审 JB-3：缓存写入前先核对请求代际——A 的迟到清单不得混入 B）。 */
  const [actionListErrorSession, setActionListErrorSession] = useState<string | null>(null);
  /** WP-6 / B7：钥匙串读取失败后的显式只读重试状态（绝不静默重建密钥）。 */
  const [bindingKeyRetryBusy, setBindingKeyRetryBusy] = useState(false);
  const [bindingKeyRetryMsg, setBindingKeyRetryMsg] = useState<string | null>(null);
  const handleRetryBindingKey = useCallback(async () => {
    if (bindingKeyRetryBusy) return;
    setBindingKeyRetryBusy(true);
    setBindingKeyRetryMsg(null);
    try {
      await retryOpenCodeBindingKey();
      setBindingKeyRetryMsg(i18n.t("mobile.openCodeNative.route.bindingKey.retryOk"));
      void refresh();
    } catch (e) {
      const reason =
        e instanceof ApiError
          ? (typeof e.data?.reason === "string" && e.data.reason) ||
            nativeErrorCode(e) ||
            "unavailable"
          : "unavailable";
      setBindingKeyRetryMsg(
        i18n.t("mobile.openCodeNative.route.bindingKey.retryFailed", { reason })
      );
    } finally {
      setBindingKeyRetryBusy(false);
    }
  }, [bindingKeyRetryBusy, refresh]);
  const concludedActionIds = useRef(new Set<string>());
  const serverActionRowsRef = useRef<{
    sessionId: string;
    rows: OpenCodeActionListEntry[];
  }>({ sessionId: "", rows: [] });
  /** 原生表单结果（R5b）：按 formId 的内存态；答案只在内存，**永不写 sessionStorage**。 */
  const [formResults, setFormResults] = useState<Record<string, FormResultState>>({});
  /** 本会话已记住的 formId（sessionStorage 只存 id；见 FORM_IDS_PREFIX）。 */
  const trackedFormIdsRef = useRef<string[]>([]);
  /** 上一次视图里的 pending 表单 id：用于判定「pending 消失」（不是用它代替结果）。 */
  const pendingFormIdsRef = useRef<Set<string>>(new Set());
  /** 首次视图已处理过：挂载/换会话时对已不在 pending 的记住 id 拉一次结果。 */
  const formResultsSeededRef = useRef(false);
  /** 结果读取单飞闸（formId 集合）：同一 formId 同时最多一个 GET。 */
  const formResultInFlightRef = useRef<Set<string>>(new Set());
  /** 结果读取代际（换会话或绑定 +1）：迟到响应不落到新目标。 */
  const formResultEpochRef = useRef(0);
  const resultBindingRef = useRef({
    sessionId,
    binding: null as string | null,
    version: readRouteVersion,
    windowIdentity,
  });
  /** 同一会话挂载后的**首次** null→已归属绑定的采纳（最多一次）。绑定落地前已
   *  发起的只读核对允许跨这唯一一次代际变化落地；真实换绑（A→B、A→B→A——即使
   *  最终 token 文本回到 A）、绑定失效后的重新采纳与用户显式重选各有自己的代际，
   *  旧回包一律丢弃。 */
  const firstBindingAdoptionRef = useRef<{ sessionId: string; epoch: number } | null>(null);
  /** 本会话是否曾持有过非空绑定：失效恢复（旧绑定被清空后重新采纳）不得借用
   *  「首绑」例外——它属于重新绑定，必须按新一代际隔离。 */
  const heldBindingRef = useRef<string | null>(null);
  /** 用户显式重选（preview→确认→reselect）的**持久来源标记**：记录最近一次用户
   *  发起的候选绑定 token。该目标落入视图前的任何 null→绑定采纳都由它屏蔽
   *  「首绑例外」——判定依据是**投影来源**（绑定是否等于重选候选），不依赖
   *  in-flight ref 的结束时点（reselect 的 await 返回早于新投影 layout 采纳）。
   *  只有用户重新发起另一次重选才覆盖；换会话清空。 */
  const userReselectTargetRef = useRef<{ sessionId: string; bindingToken: string } | null>(null);
  /** 该候选是否仍未被首次视图采纳（采纳后屏蔽自然失效，无需在 finally 清）。 */
  const userReselectSettledRef = useRef<string | null>(null);

  // 仅登记已落锚、即将提交的动作。首建只延续该 ID 的回执，不延续旧写门、选择或列表。
  const firstReceipts = useRef(
    new Map<string, FirstRouteTarget & { adopted: boolean; modeTarget?: string }>()
  );
  useLayoutEffect(() => {
    const receipts = firstReceipts.current;
    return () => receipts.clear();
  }, []);
  const trackFirstReceipt = useCallback(
    (slot: string, actionId: string, modeTarget?: string) => {
      firstReceipts.current.delete(slot);
      if (
        !view ||
        view.routeVersion !== null ||
        !windowIdentity?.trim() ||
        !frozenHostId.trim() ||
        currentConfirmedHostId() !== frozenHostId ||
        windowDetached ||
        staleWindowRead ||
        readFailed ||
        viewPairingEpoch !== pairingEpoch ||
        reselectingRef.current ||
        reselectCheckRef.current !== null ||
        reselectUnconfirmed ||
        !isExclusivePhysicalTarget(view) ||
        (slot === "stop" && !view.objectRevision?.trim())
      )
        return;
      firstReceipts.current.set(slot, {
        actionId,
        view,
        windowIdentity,
        hostId: frozenHostId,
        pairingEpoch,
        adopted: false,
        modeTarget,
      });
    },
    [
      view,
      windowIdentity,
      frozenHostId,
      windowDetached,
      staleWindowRead,
      readFailed,
      viewPairingEpoch,
      pairingEpoch,
      reselectUnconfirmed,
    ]
  );

  const continuedReceipt = useCallback((slot: string, actionId: string) => {
    const first = firstReceipts.current.get(slot);
    return (
      first?.adopted === true &&
      first.actionId === actionId &&
      !concludedActionIds.current.has(actionId) &&
      currentConfirmedHostId() === first.hostId &&
      currentPairingEpoch() === first.pairingEpoch
    );
  }, []);

  useLayoutEffect(() => {
    const previous = resultBindingRef.current;
    for (const [slot, first] of firstReceipts.current) {
      const adopt = !first.adopted && previous.version === null && readRouteVersion === 1;
      const permission = slot.startsWith("decide:") ? slot.slice(7) : null;
      const matchesRequest =
        !permission ||
        view?.pending.some(
          (item) =>
            item.kind === "permission" &&
            item.id === permission &&
            !!item.context_token?.trim() &&
            first.view.pending.some(
              (old) =>
                old.kind === "permission" &&
                old.id === permission &&
                old.context_token === item.context_token
            )
        );
      if (
        !view ||
        windowDetached ||
        staleWindowRead ||
        readFailed ||
        viewPairingEpoch !== pairingEpoch ||
        fromAnotherRouteTarget(first, view, windowIdentity, frozenHostId) ||
        (!adopt && readRouteVersion !== (first.adopted ? 1 : null)) ||
        !matchesRequest ||
        (slot === "stop" &&
          view.runtimeState === "running" &&
          view.objectRevision !== first.view.objectRevision)
      ) {
        firstReceipts.current.delete(slot);
        if (!first.adopted) continue;
        // 旧对象的结果只留原号核对入口，不能挂到下一回合或同 ID 新审批。
        if (slot === "stop" && stopReceiptActionRef.current === first.actionId) clearStopReceipt();
        if (permission)
          setDecisionNotes((notes) => {
            if (!notes[permission]) return notes;
            const next = { ...notes };
            delete next[permission];
            return next;
          });
      } else if (adopt) first.adopted = true;
    }
  }, [
    readRouteVersion,
    view,
    windowDetached,
    staleWindowRead,
    readFailed,
    viewPairingEpoch,
    pairingEpoch,
    windowIdentity,
    frozenHostId,
    clearStopReceipt,
  ]);
  useLayoutEffect(() => {
    const previous = resultBindingRef.current;
    const bindingChanged = previous.sessionId !== sessionId || previous.binding !== readBinding;
    const windowChanged = previous.windowIdentity !== windowIdentity;
    if (windowChanged && !bindingChanged && previous.version === readRouteVersion) {
      retractEpochRef.current += 1;
    }
    if (bindingChanged || previous.version !== readRouteVersion) {
      sendBindingEpochRef.current += 1;
      stopActionEpochRef.current += 1;
      if (!firstReceipts.current.get("stop")?.adopted) clearStopReceipt();
      stoppingRef.current = false;
      setStopping(false);
    }
    if (previous.sessionId !== sessionId) {
      firstBindingAdoptionRef.current = null;
      heldBindingRef.current = null;
      userReselectTargetRef.current = null;
      userReselectSettledRef.current = null;
    }
    // 投影来源判定：绑定来自用户显式重选候选 ⇒ 该次 null→绑定不是首绑。
    const fromUserReselect =
      readBinding !== null &&
      userReselectTargetRef.current !== null &&
      userReselectTargetRef.current.sessionId === sessionId &&
      userReselectTargetRef.current.bindingToken === readBinding &&
      userReselectSettledRef.current !== readBinding;
    if (fromUserReselect) userReselectSettledRef.current = readBinding;
    if (
      bindingChanged &&
      previous.sessionId === sessionId &&
      previous.binding === null &&
      readBinding !== null &&
      !fromUserReselect &&
      firstBindingAdoptionRef.current === null &&
      heldBindingRef.current === null
    ) {
      // 同一会话挂载后的**第一次** null→已归属绑定：记录采纳时的新代际，作为
      // 「绑定落地前已发起」的只读核对可跨过的唯一一次代际变化。曾持有过绑定的
      // 失效重绑、显式重选与随后的 null→绑定都不登记，保持换代硬隔离。
      firstBindingAdoptionRef.current = { sessionId, epoch: sendBindingEpochRef.current };
    }
    if (readBinding !== null) heldBindingRef.current = readBinding;
    if (bindingChanged) {
      attachmentEpoch.current += 1;
      if (previous.sessionId === sessionId && previous.binding) {
        const snapshotItems: NativeAttachment[] = attachmentSnapshot.current.map((item) =>
          item.status === "uploading"
            ? { ...item, status: "failed", path: undefined, errorCode: "upload_interrupted" }
            : item
        );
        attachmentDrafts.current.set(previous.binding, {
          items: snapshotItems,
          budget: new Map(attachmentBudget.current),
        });
      } else if (previous.sessionId !== sessionId) {
        attachmentDrafts.current.clear();
      }
      for (const controller of attachmentControllers.current.values()) controller.abort();
      attachmentControllers.current.clear();
      // 只按**当前绑定**恢复：绑定一变（换服务/换标签页）就不恢复旧附件，
      // 否则 A 的附件会被带进 B（隔离测试抓到过）。布局重挂首帧无绑定时不恢复，
      // 属已知缺口（见 progress.md），不用会话兜底换隔离性。
      const restored = readBinding ? attachmentDrafts.current.get(readBinding) : undefined;
      attachmentBudget.current = new Map(restored?.budget ?? []);
      setAttachments(restored?.items ?? []);
    }
    if (bindingChanged || previous.version !== readRouteVersion) {
      formResultEpochRef.current += 1;
      formResultInFlightRef.current.clear();
      trackedFormIdsRef.current = readBinding
        ? readTrackedFormIds(sessionId, readBinding, windowIdentity)
        : [];
      pendingFormIdsRef.current = new Set();
      formResultsSeededRef.current = false;
      setFormResults({});
      agentFetchSeqRef.current += 1;
      agentActionEpochRef.current += 1;
      const keepMode = firstReceipts.current.get("mode")?.adopted;
      if (keepMode && pendingAgentSwitchReadRef.current) {
        pendingAgentSwitchReadRef.current.epoch = agentActionEpochRef.current;
      } else {
        pendingAgentSwitchReadRef.current = null;
        setAgentReadStale(false);
      }
      agentCurrentRef.current = null;
      setAgentRead(null);
      setAgentChoice("");
      agentSwitchingRef.current = false;
      setAgentSwitching(false);
      if (!keepMode) {
        setAgentNotice(null);
        setAgentError(false);
        setAgentPendingProof(null);
      }
      if (!firstReceipts.current.get("send")?.adopted) setReceipt(null);
      returningRef.current = false;
      setReturning(false);
      setForceOffer(null);
      forceBindingRef.current = null;
      forceVersionRef.current = null;
      forceActionIdsRef.current = null;
      retractEpochRef.current += 1;
      retractingRef.current = false;
      setRetractingId(null);
      setRetractNotes({});
      setReEditNotice(null);
      decisionEpochRef.current += 1;
      decisionSeqRef.current += 1;
      decisionSeqByItemRef.current = {};
      decidingRef.current.clear();
      decisionVerifyingRef.current.clear();
      const kept = new Set(
        [...firstReceipts.current].filter(([, first]) => first.adopted).map(([slot]) => slot)
      );
      setDecisionNotes((notes) =>
        Object.fromEntries(Object.entries(notes).filter(([id]) => kept.has("decide:" + id)))
      );
      setDeciding({});
      setDecisionVerifying(null);
    }
    resultBindingRef.current = {
      sessionId,
      binding: readBinding,
      version: readRouteVersion,
      windowIdentity,
    };
  }, [sessionId, readBinding, readRouteVersion, windowIdentity, clearStopReceipt]);

  useEffect(
    () => () => {
      sendEpochRef.current += 1;
      retractEpochRef.current += 1;
      sendBindingEpochRef.current += 1;
      attachmentEpoch.current += 1;
      for (const controller of attachmentControllers.current.values()) controller.abort();
      attachmentControllers.current.clear();
    },
    []
  );

  // 换会话：清草稿、附件、回执与恢复锚视图（锚按会话键存，换回来仍是各自的那一个）
  useEffect(() => {
    setConnectionDetailsOpen(false);
    setActionConnectivity(null);
    setAnchorVerifyNotice(null);
    setDismissedAnchorChecks(new Set());
    for (const entry of autoVerifyTimersRef.current.values()) entry.clear(entry.handle);
    autoVerifyTimersRef.current.clear();
    autoVerifyDoneRef.current.clear();
    setDraft("");
    draftRevision.current += 1;
    attachmentBudget.current.clear();
    setAttachments([]);
    setReceipt(null);
    setRetractNotes({});
    setReturnError(null);
    setVerifyErrorCode(null);
    setVerifyFailed(false);
    setVerifyMissing(false);
    setAnchor(readAnchor(sessionId, windowIdentity));
    sendAnchorBindingRef.current = null;
    setReEditNotice(null);
    sendEpochRef.current += 1; // 旧会话的在途回执作废
    retractEpochRef.current += 1;
    // m-1：三个在途闸与对应展示态一起复位（只复位 sending 会在换会话后把
    // 「核对中…/撤回中…」永久挂在界面上，并且 ref 仍为 true 会挡住新会话的核对）
    sendingRef.current = false;
    verifyingRef.current = false;
    retractingRef.current = false;
    setSending(false);
    setVerifying(false);
    setRetractingId(null);
    // 审批结论是**会话内事实**：换会话后不得把上一会话的「已提交」带到新会话
    decisionSeqRef.current += 1;
    decisionEpochRef.current += 1;
    decisionSeqByItemRef.current = {};
    decidingRef.current.clear();
    decisionVerifyingRef.current.clear();
    setDecisionNotes({});
    setDeciding({});
    setDecisionVerifying(null);
    // 表单结果同样是会话内事实：换会话清空内存态，只从**本会话自己**的 formId 锚恢复。
    // 必须在这里按新会话重新载入锚（不能留空）：否则首帧「已不在 pending」的记住 id
    // 没有候选，已答结果就永远不发起回读（实机复验发现：结果读到了却不归位）。
    formResultEpochRef.current += 1;
    formResultInFlightRef.current.clear();
    trackedFormIdsRef.current = readBinding
      ? readTrackedFormIds(sessionId, readBinding, windowIdentity)
      : [];
    pendingFormIdsRef.current = new Set();
    formResultsSeededRef.current = false;
    setFormResults({});
  }, [sessionId, windowIdentity]);

  /** 按 formId 只读回读官方结果（R5b）：答案只进内存，绝不写 sessionStorage/动作账本。
   *  读不到只标记「结果未读到」，formId 保留（刷新或下次定案还能再试）。 */
  const loadFormResult = useCallback(
    (formId: string) => {
      if (formId === "" || !readBinding || formResultInFlightRef.current.has(formId)) return;
      const epoch = formResultEpochRef.current;
      formResultInFlightRef.current.add(formId);
      setFormResults((prev) => ({ ...prev, [formId]: { kind: "loading" } }));
      void fetchNativeFormResult(sessionId, formId, undefined, readBinding, windowIdentity)
        .then((result) => {
          if (formResultEpochRef.current !== epoch || readBindingRef.current !== readBinding)
            return;
          setFormResults((prev) => ({ ...prev, [formId]: { kind: "ok", result } }));
        })
        .catch(() => {
          if (formResultEpochRef.current !== epoch || readBindingRef.current !== readBinding)
            return;
          setFormResults((prev) => ({ ...prev, [formId]: { kind: "error" } }));
        })
        .finally(() => {
          if (formResultEpochRef.current === epoch) formResultInFlightRef.current.delete(formId);
        });
    },
    [sessionId, readBinding, windowIdentity]
  );

  /** 卡片定案回调（confirmed/settled/409）：确保 formId 已记住，并立刻回读官方结果。 */
  const handleFormSettled = useCallback(
    (formId: string) => {
      if (formId === "") return;
      if (!trackedFormIdsRef.current.includes(formId)) {
        const next = [...trackedFormIdsRef.current, formId].slice(-MAX_TRACKED_FORM_IDS);
        trackedFormIdsRef.current = next;
        if (readBinding) writeTrackedFormIds(sessionId, readBinding, next, windowIdentity);
      }
      loadFormResult(formId);
    },
    [loadFormResult, sessionId, readBinding, windowIdentity]
  );

  // 表单列表暂不可读不等于题组已定案。只保留同一绑定上次挂载的题卡，
  // 缺证时不渲染交互控件，恢复时仍由本次正式题面逐字段校验本地草稿。
  const formScope = JSON.stringify([sessionId, windowIdentity, view?.bindingToken]);
  const [lastForms, setLastForms] = useState<{
    scope: string;
    forms: Extract<PendingView, { kind: "form" }>[];
  } | null>(null);
  useLayoutEffect(() => {
    if (!view || view.sessionId !== sessionId) return;
    if (view.formsUnavailable) {
      setLastForms((previous) => (previous?.scope === formScope ? previous : null));
      return;
    }
    const forms = view.pending.filter((p) => p.kind === "form");
    setLastForms(forms.length > 0 ? { scope: formScope, forms } : null);
  }, [sessionId, formScope, view]);
  const pendingRows =
    view?.formsUnavailable && lastForms?.scope === formScope
      ? [...view.pending.filter((p) => p.kind !== "form"), ...lastForms.forms]
      : (view?.pending ?? []);

  // 视图到达/刷新：收集 pending 表单 id（只存 id）；对「刚消失」与「挂载时已不在 pending」
  // 的记住 id 拉官方结果。**不以 pending 消失代替结果**：这里只是发起只读回读。
  useEffect(() => {
    // 视图与当前会话必须同源：换会话的首帧里 hook 还持有上一会话的视图，直接忽略，
    // 否则会把上一会话的表单 id 记进新会话（跨会话串结果）。
    if (view === null || view.sessionId !== sessionId || view.formsUnavailable) return;
    const pendingIds = view.pending
      .filter((item): item is Extract<PendingView, { kind: "form" }> => item.kind === "form")
      .map((item) => item.id);
    const pending = new Set(pendingIds);
    // 首帧的 ref 可能还是空的（layout effect 尚未按本绑定载入，或视图先于绑定到达）：
    // 直接从本会话的存储锚取一次并合并，否则「已不在 pending」的已答表单永远不会回读
    // （实机复验发现：formId 记着，却一次 GET 都不发，结果无处归位）。
    const persisted = readBinding ? readTrackedFormIds(sessionId, readBinding, windowIdentity) : [];
    let tracked = Array.from(new Set([...persisted, ...trackedFormIdsRef.current]));
    for (const id of pendingIds) {
      if (!tracked.includes(id)) tracked = [...tracked, id];
    }
    tracked = tracked.slice(-MAX_TRACKED_FORM_IDS);
    trackedFormIdsRef.current = tracked;
    if (readBinding) writeTrackedFormIds(sessionId, readBinding, tracked, windowIdentity);

    const vanished = tracked.filter((id) => pendingFormIdsRef.current.has(id) && !pending.has(id));
    const initial = !formResultsSeededRef.current;
    formResultsSeededRef.current = true;
    pendingFormIdsRef.current = pending;
    const candidates = new Set(vanished);
    if (initial) {
      // 刷新后恢复：本会话记住过的 id，只要当前不在 pending 就按 id 重读一次。
      for (const id of tracked) {
        if (!pending.has(id)) candidates.add(id);
      }
    }
    for (const id of candidates) loadFormResult(id);
  }, [loadFormResult, readBinding, sessionId, view, windowIdentity]);

  const dismissConcludedRow = useCallback((targetSession: string, actionId: string) => {
    if (targetSession === sessionIdRef.current) {
      concludedActionIds.current.add(actionId);
      setOriginalWindowChecks((previous) => {
        if (!previous.has(actionId)) return previous;
        const next = new Map(previous);
        next.delete(actionId);
        return next;
      });
      setReEditNotice((current) =>
        typeof current === "object" && current?.actionId === actionId ? null : current
      );
      setRetractNotes((current) => {
        const key = Object.keys(current).find((id) => current[id].actionId === actionId);
        if (!key) return current;
        const next = { ...current };
        delete next[key];
        return next;
      });
      const cache = serverActionRowsRef.current;
      if (cache.sessionId === targetSession)
        cache.rows = cache.rows.filter((row) => row.actionId !== actionId);
      // 服务端独有行没有本地存储事件，终态也要同步退出列表。
      setAnchorRows((current) =>
        current.sessionId === targetSession && current.rows.some((row) => row.actionId === actionId)
          ? { ...current, rows: current.rows.filter((row) => row.actionId !== actionId) }
          : current
      );
    }
  }, []);
  useLayoutEffect(
    () =>
      subscribeActionConclusions((scope, id, origin) => {
        if (scope === sessionId && origin === windowIdentity && !concludedActionIds.current.has(id))
          dismissConcludedRow(scope, id);
      }),
    [dismissConcludedRow, sessionId, windowIdentity]
  );
  const firstInboxEdit = useRef<FirstInboxEdit | null>(null);
  const removeConcludedAnchor = useCallback(
    (targetSession: string, actionId: string, receipt?: ActionView) => {
      // 只让仍在途的首次取稿接收同号核对结果。清锚本身没有取稿语义。
      const first = firstInboxEdit.current;
      if (
        first &&
        first.actionId === actionId &&
        first.view.sessionId === targetSession &&
        !concludedActionIds.current.has(actionId) &&
        receipt?.actionId === actionId &&
        receipt.state === "settled" &&
        receipt.reasonCode === "inbox_cancelled" &&
        (receipt.nativeId == null || receipt.nativeId === first.item.id)
      )
        first.cancellation = receipt;
      dismissConcludedRow(targetSession, actionId);
      resolveStoredControl(targetSession, actionId, windowIdentity);
      if (windowIdentity && readAnchor(targetSession) === actionId)
        writeAnchor(targetSession, null);
      removeActionAnchor(targetSession, actionId, windowIdentity);
    },
    [windowIdentity, dismissConcludedRow]
  );

  /** 恢复锚 → 「未确认动作」列表：读本会话锚，逐条读当前状态，**只有结论性状态**才剪除。
   *  与 `view.pending` 完全解耦：卡片卸载、pending 消失、页面重挂都从这里恢复。
   *  锚模块在增删时派发同页事件，用于即时刷新；挂载/换会话时也主动同步一次。
   *
   *  **刚落的锚不自动读**：写锚发生在 `POST /actions` 之前，派发窗口内
   *  `GET /actions/{id}` 可能必然 404；跳过年轻锚只是省一次读。404 在任何锚龄下都
   *  只表示「当前没查到」——绝不删锚，行与只读核对入口一律保留。 */
  const readActionListAllowed =
    view?.sessionId === sessionId
      ? view.readCapabilities?.readActionList === true
      : error !== null && initialReadActionList === true;
  const readActionListRef = useRef(false);
  const actionListRequestSeqRef = useRef(0);
  useLayoutEffect(() => {
    readActionListRef.current = readActionListAllowed;
    actionListRequestSeqRef.current += 1;
    if (!readActionListAllowed) {
      serverActionRowsRef.current = { sessionId, rows: [] };
      setActionListErrorSession(null);
      const local = readWindowActionAnchors(sessionId, windowIdentity);
      const legacy = windowIdentity ? readAnchor(sessionId) : null;
      if (legacy && !local.some((row) => row.actionId === legacy)) {
        local.push({ actionId: legacy, kind: "send", targetId: sessionId, at: 0 });
      }
      setAnchorRows({ sessionId, rows: local });
    }
    return () => {
      actionListRequestSeqRef.current += 1;
    };
  }, [sessionId, windowIdentity, readActionListAllowed]);
  const syncActionAnchors = useCallback(
    (listOnly = false, localOnly = false) => {
      const stored = readWindowActionAnchors(sessionId, windowIdentity);
      const foreignIds = new Set(
        readActionAnchors(sessionId)
          .filter((item) => item.windowIdentity && item.windowIdentity !== windowIdentity)
          .map((item) => item.actionId)
      );
      const legacySend = windowIdentity ? readAnchor(sessionId) : null;
      if (legacySend && !stored.some((item) => item.actionId === legacySend)) {
        stored.push({ actionId: legacySend, kind: "send", targetId: sessionId, at: 0 });
      }
      const epoch = listOnly || localOnly ? anchorEpochRef.current : (anchorEpochRef.current += 1);
      const previousListEpoch = actionListSuccessEpochRef.current;
      const now = Date.now();
      // J2（无本地锚发现）：合并服务端清单——**代际先验再写缓存**（JB-3：请求回包
      // 先核对请求代际，A 的迟到清单不得写入 B 的缓存），且**按会话隔离重建**（每次
      // 用当前会话的本地锚与本次服务端清单重算，不做追加式合并——迟到行自然失效）。
      const cachedForSession =
        serverActionRowsRef.current.sessionId === sessionId
          ? serverActionRowsRef.current.rows.filter(
              (row) =>
                !foreignIds.has(row.actionId) && !concludedActionIds.current.has(row.actionId)
            )
          : [];
      setAnchorRows({
        sessionId,
        rows: mergeServerActionAnchors(stored, cachedForSession),
      });
      if (localOnly) return;
      if (readActionListRef.current) {
        const listSeq = (actionListRequestSeqRef.current += 1);
        void fetchOpenCodeSessionActions(sessionId, windowIdentity)
          .then((server) => {
            if (
              anchorEpochRef.current !== epoch ||
              listSeq !== actionListRequestSeqRef.current ||
              !readActionListRef.current
            )
              return;
            actionListSuccessEpochRef.current += 1;
            setActionListErrorSession(null);
            const currentForeignIds = new Set(
              readActionAnchors(sessionId)
                .filter((item) => item.windowIdentity && item.windowIdentity !== windowIdentity)
                .map((item) => item.actionId)
            );
            const filtered = server.filter((row) => {
              if (currentForeignIds.has(row.actionId)) return false;
              const terminal =
                row.state === "confirmed" ||
                row.state === "settled" ||
                row.state === "not_accepted" ||
                row.state === "unknown_confirmed" ||
                (row.state === "not_sent" && Boolean(row.reasonCode));
              const locallyAbandoned =
                (row.state === "unconfirmed" || row.state === "acknowledged") &&
                row.reasonCode === "user_abandoned";
              if (terminal || locallyAbandoned) {
                removeConcludedAnchor(sessionId, row.actionId);
                return false;
              }
              return !concludedActionIds.current.has(row.actionId);
            });
            const previous =
              serverActionRowsRef.current.sessionId === sessionId
                ? serverActionRowsRef.current.rows
                : [];
            serverActionRowsRef.current = { sessionId, rows: filtered };
            const local = readWindowActionAnchors(sessionId, windowIdentity).filter(
              (row) => !concludedActionIds.current.has(row.actionId)
            );
            const legacy = windowIdentity ? readAnchor(sessionId) : null;
            if (
              legacy &&
              !concludedActionIds.current.has(legacy) &&
              !local.some((row) => row.actionId === legacy)
            ) {
              local.push({ actionId: legacy, kind: "send", targetId: sessionId, at: 0 });
            }
            setAnchorRows({ sessionId, rows: mergeServerActionAnchors(local, filtered) });
            setDeadActionIds((prev) => {
              const next = new Set(prev);
              for (const row of previous) next.delete(row.actionId);
              for (const row of local) next.delete(row.actionId);
              for (const row of filtered) {
                if (row.runtimeDead === true) next.add(row.actionId);
                else next.delete(row.actionId);
              }
              return next;
            });
          })
          .catch(() => {
            if (
              anchorEpochRef.current === epoch &&
              listSeq === actionListRequestSeqRef.current &&
              readActionListRef.current
            )
              setActionListErrorSession(sessionId);
          });
      }
      if (listOnly) return;
      for (const item of stored) {
        if (now - item.at < ANCHOR_AUTO_REREAD_MS) continue; // 年轻锚：不自动 GET（仅省读）
        void readOpenCodeAction(item.actionId)
          .then((action) => {
            if (anchorEpochRef.current !== epoch) return;
            // patch6 O-M9-2 ②：恢复重读同时刷新 M3 死代际呈现面。「尚未接管」面
            // （view 认领 409，路由行 active 指向死亡代际）没有投影换代键可触发
            // 重derive——出口必须由账本宣告（`runtimeDead`，与 confirm-unknown 权威
            // 闸同一 process_fact 判定惯例）直接驱动；缺席 = 未判定 ≠ 死亡：不猜，
            // fail-closed 不变（权威闸仍在 confirm-unknown 端点）。
            if (
              actionListSuccessEpochRef.current === previousListEpoch &&
              !serverActionRowsRef.current.rows.some((row) => row.actionId === action.actionId)
            ) {
              setDeadActionIds((prev) => {
                const next = new Set(prev);
                if (action.runtimeDead === true) next.add(action.actionId);
                else next.delete(action.actionId);
                return next;
              });
            }
            if (isConclusiveAction(action) || isUserAbandoned(action)) {
              removeConcludedAnchor(sessionId, action.actionId, action); // 事件会再同步一次
            }
            // 非结论性状态（unconfirmed/dispatching/…）：保持行与只读核对入口
          })
          .catch(() => {
            if (anchorEpochRef.current !== epoch) return;
            // 404 与其余失败都只是「这次没读到」：锚与行都保留，核对按钮仍可点
          });
      }
    },
    [sessionId, windowIdentity, removeConcludedAnchor]
  );

  /** M3（P1-c）：已受理行的死代际重derive触发键 = 当前服务代际身份（serviceId + pid）。
   *  投影换代（原服务死亡/被替换）⇒ 键变化 ⇒ 按 action ID 重读账本一次，刷新呈现面。
   *  挂载首帧不重读（挂载面的恢复同步由 `syncActionAnchors` 的既有自动重读承担，
   *  避免同一锚一帧双读）；投影更新但代际未变 ⇒ 键不变 ⇒ 零额外读。 */
  const deadGenerationKeyRef = useRef<string | null>(null);
  useEffect(() => {
    anchorSessionEpochRef.current += 1;
    concludedActionIds.current.clear();
    setOriginalWindowChecks(new Map());
    setActionListErrorSession(null);
    setAnchorChecks({});
    setAnchorVerifying(null);
    // 旧页的 finally 不能清理新页请求，故随核对代际一起释放旧页忙态。
    originalBusyRef.current.clear();
    setOriginalBusy(new Map());
    setAbandonAnchorBusy(null);
    setAbandonAnchorError(null);
    anchorVerifyingRef.current.clear();
    setDeadActionIds(new Set());
    deadGenerationKeyRef.current = null;
    syncActionAnchors();
    const onAnchorChanged = (event: Event): void => {
      const detail = (event as CustomEvent<{ sessionId?: string; localOnly?: boolean }>).detail;
      if (detail?.sessionId !== undefined && detail.sessionId !== sessionId) return;
      syncActionAnchors(false, detail?.localOnly === true);
    };
    globalThis.addEventListener?.(ACTION_ANCHOR_CHANGED_EVENT, onAnchorChanged);
    return () => {
      anchorSessionEpochRef.current += 1;
      globalThis.removeEventListener?.(ACTION_ANCHOR_CHANGED_EVENT, onAnchorChanged);
    };
  }, [sessionId, syncActionAnchors]);

  useEffect(() => {
    if (readActionListAllowed) syncActionAnchors(true);
  }, [readActionListAllowed, syncActionAnchors]);

  const runtimeIdentityKey = view?.bindingToken
    ? `${sessionId}:${view.serviceId ?? ""}:${view.servicePid ?? 0}:${view.bindingToken}`
    : null;
  useEffect(() => {
    if (!runtimeIdentityKey || deadGenerationKeyRef.current === runtimeIdentityKey) return;
    const firstArrival = deadGenerationKeyRef.current === null;
    deadGenerationKeyRef.current = runtimeIdentityKey;
    if (firstArrival) return; // 首帧交给既有恢复同步，不双读
    syncActionAnchors();
  }, [runtimeIdentityKey, syncActionAnchors]);

  const uploading = attachments.some((a) => a.status === "uploading");
  /** 失败附件 = 锁写判据（F4）：发送若此刻放行，`attachmentPaths` 会悄悄少掉这一项，
   *  用户以为带上了、实际只发正文。只有移除或重选（新条目）后才恢复。 */
  const uploadFailed = attachments.some((a) => a.status === "failed");
  /** 本次可发送的附件引用 = 发送载荷 `attachmentPaths` 的实际取值：原生路由**优先
   *  objectId**（不透明上传对象身份，后端按对象校验并原子消费）；旧主机/无 objectId
   *  的条目回退 path。两者都空（上传未拿到任何身份）不进入列表。 */
  const readyAttachmentRefs = useMemo(
    () =>
      attachments.flatMap((a) => {
        if (a.status !== "ready") return [];
        if (typeof a.objectId === "string" && a.objectId.trim()) return [a.objectId];
        if (typeof a.path === "string" && a.path.trim()) return [a.path];
        return [];
      }),
    [attachments]
  );
  /** 能力表「缺键 = 未判定 = 不可用」（与后端 `require_capability` 同口径）：
   *  只有显式 `allowed === true` 才放行；缺席/拒绝一律按不可用处理。 */
  const owned = view?.route === "opencode_native";
  /** 只读原生**展示面**（归属原因码在场时仍展示正文/表单/模式）：只决定呈现与
   *  只读卡挂载，**不是**整表写门——写准入只看后端 `bindingRequired` 与逐操作
   *  能力（公共归属已证、仅缺 Send 时该原因码仍会下发，但不得连带锁审批/答题等）。 */
  const readOnlyNative = view?.routeReasonCode === "OC_INSTANCE_OWNERSHIP_UNVERIFIED";
  /** 当前模式是否支持「重选目标」。
   *
   *  `OC_PLATFORM_UNVERIFIED` = 该平台没有原生读/写能力（Windows 当前档位）：
   *  此时重选只会再次拿到同一个平台拒绝，属**当前平台做不到的操作**，必须隐藏，
   *  只保留「重读」与返回看板。其余失败（传输/超时/绑定失效）仍需重选出路。 */
  const readErrorCode = error === null ? null : nativeErrorCode(error);
  const reselectSupported =
    readErrorCode !== "OC_PLATFORM_UNVERIFIED" &&
    (view?.sessionId === sessionId
      ? view.readCapabilities?.reselect === true
      : error !== null && initialReselect === true);
  /** 新契约是否已下发 `bindingRequired` 布尔值：新后端已把「公共归属未证」与
   *  Send 准入解耦——公共归属已证但仅缺 Send 时下发 `bindingRequired=false`，
   *  审批/答题/停止/SetAgent 由各自能力独立决定。此时**不得**再用 routeReasonCode
   *  整表锁写；字段缺席 = 旧后端/旧夹具，保持既有保守推断（不放宽旧后端写准入）。 */
  const bindingFieldDecided = view?.bindingRequired === true || view?.bindingRequired === false;
  /** 旧契约回退：逐窗视角下任何非空 routeReasonCode（含 OC_ROUTE_WINDOW_MISMATCH
   *  等路由阻断）整表锁写；新契约显式下发字段后由 `bindingRequired` 与逐操作能力
   *  决定。首次发送前 routeReasonCode=null 不受影响。 */
  const routeWriteBlocked =
    !bindingFieldDecided && windowIdentity !== undefined && view?.routeReasonCode != null;
  /** 公共归属未证 = **整表只读**的唯一来源：新契约只看后端 `bindingRequired`；
   *  旧契约（字段缺席）沿用归属原因码/逐窗路由阻断的保守推断。 */
  const bindingRequired =
    view?.bindingRequired === true ||
    (!bindingFieldDecided && (readOnlyNative || routeWriteBlocked));
  /** 后端要求绑定时保持只读；桌面进程观察不能替代实例归属证据。 */
  const identityRefused =
    bindingRequired && view?.routeReasonCode === "OC_INSTANCE_OWNERSHIP_UNVERIFIED";
  /** 只认后端扫描到的桌面进程参数；前端按钮不能替代桌面重连；
   *  且 desktopBound **不得**覆盖身份拒绝（identityRefused ⇒ 恒锁）。 */
  const bindingBound = !bindingRequired;
  /** I2：读取失败 ⇒ 手里的 view 只是「最后成功视图」的旧快照，不是当前可写视图。
   *  所有**新**原生写入口（发送/答题/审批/停止/撤回/模式）一律锁；已有动作的
   *  只读核对不受影响；失败原因与「重新读取」入口只挂在会话级错误块（R3 一处解释）。
   *  恢复（下一次成功读取清掉 error）后自动回到正常态，草稿/锚/题卡全程不动。 */
  // P3-3：逐窗身份也进本作用域——同 SID 双窗切换时队列暂停态/绑定拒绝/队列组件
  // 都必须按窗口重挂，绝不把 A 窗的本地控制状态带进 B 窗。
  const bindingScope = JSON.stringify([sessionId, windowIdentity, readBinding, view?.routeVersion]);
  useLayoutEffect(() => {
    setOutboxPaused(false);
    setOutboxControl(null);
  }, [bindingScope, view?.readCapabilities?.readOutbox]);
  const [bindingRefusal, setBindingRefusal] = useState<{ scope: string; code: string } | null>(
    null
  );
  const currentRefusal = bindingRefusal?.scope === bindingScope ? bindingRefusal.code : null;
  const bindingRefused = currentRefusal === "OC_BINDING_STALE";
  const recordBindingRefusal = useCallback(
    (code: string | null) => {
      const normalized = code?.trim().toUpperCase();
      if (normalized && BINDING_DEAD_RESELECT_CODES.has(normalized)) {
        setBindingRefusal({ scope: bindingScope, code: normalized });
      }
    },
    [bindingScope]
  );
  /** 整表写门 = 公共归属已证（bindingBound）+ 读取健康：routeReasonCode 只作
   *  原因码展示，不再整表锁写；各写操作由自己的 capability 逐项放行/禁用
   *  （send / permission_once / permission_reject / answer_group /
   *  stop_session / set_agent / retract / promote_inbox）。 */
  const sharedWindowScope = view?.routeReasonCode === "OC_WINDOW_SCOPE_SHARED";
  const sharedSession =
    view?.attributionTrack === "physical_v2" &&
    view.admissionEvidence?.sharedSession === true &&
    !sharedWindowScope;
  const writeGateOpen =
    Boolean(readBinding?.trim()) &&
    bindingBound &&
    !windowWriteBlocked &&
    !readFailed &&
    !bindingRefused &&
    !sharedWindowScope;
  /** 模式读取只依据独立读取能力，缺省按不可用处理，不能借用模式写能力。 */
  const agentViewApplicable = view?.readCapabilities?.readAgents === true;
  // 详情与独立名单必须来自同一窗、同一修订。新详情到达的这一帧即撤掉旧选择。
  const agentReadScope = JSON.stringify([bindingScope, view?.capabilityRevision]);
  const agentView = agentRead?.scope === agentReadScope ? agentRead.value : null;
  const modeDialog = useRef<HTMLDialogElement>(null);
  const [modeOpen, setModeOpen] = useState(false);
  // 独立读取的失败只属于该绑定。重试成功后解除，旧请求仍由序号闸拦截。
  const [failedAgentReadScope, setFailedAgentReadScope] = useState<string | null>(null);
  // 旧名单保留只读展示；新详情到达后仍须等本次名单成功，不能续用先前选项。
  useLayoutEffect(() => {
    setModeOpen(false);
    if (!windowWriteBlocked) return;
    setAgentChoice("");
    setFailedAgentReadScope(bindingScope);
  }, [windowWriteBlocked, bindingScope]);
  useEffect(() => {
    if (!modeDialog.current) setModeOpen(false);
  }, [agentView, agentViewApplicable, outboxControl]);
  const agentReadAllowedRef = useRef(agentViewApplicable);
  useLayoutEffect(() => {
    agentReadAllowedRef.current = agentViewApplicable && !windowWriteBlocked;
    agentFetchSeqRef.current += 1;
    return () => {
      agentFetchSeqRef.current += 1;
    };
  }, [
    agentViewApplicable,
    sessionId,
    readBinding,
    windowIdentity,
    agentReadScope,
    windowWriteBlocked,
  ]);
  useEffect(() => {
    const seq = (agentFetchSeqRef.current += 1);
    if (windowWriteBlocked) return;
    if ((!owned && !readOnlyNative) || !readBinding || !agentViewApplicable) {
      setAgentRead(null);
      agentCurrentRef.current = null;
      return;
    }
    let alive = true;
    let retryTimer: ReturnType<typeof setTimeout> | null = null;
    const retryDelaysMs = [300, 600, 1200];
    const runFetch = (attempt: number) => {
      void fetchOpenCodeAgents(sessionId, undefined, readBinding, windowIdentity)
        .then((next) => {
          if (!alive || seq !== agentFetchSeqRef.current) return;
          if (
            !Array.isArray(next.options) ||
            (next.current !== null && (typeof next.current !== "string" || !next.current.trim())) ||
            (next.unspecified === true && next.current !== null) ||
            next.options.some(
              (option) =>
                !option ||
                typeof option.id !== "string" ||
                !option.id.trim() ||
                typeof option.name !== "string" ||
                !option.name.trim()
            ) ||
            new Set(next.options.map((option) => option.id)).size !== next.options.length
          ) {
            throw new Error("Invalid native agent options");
          }
          const pending = pendingAgentSwitchReadRef.current;
          const settledRead =
            pending?.binding === readBinding && pending.epoch === agentActionEpochRef.current;
          if (settledRead && next.current !== null) pendingAgentSwitchReadRef.current = null;
          setFailedAgentReadScope(null);
          setAgentRead({ scope: agentReadScope, value: next });
          setAgentReadStale(next.current === null && (settledRead || next.unspecified !== true));
          const nextCurrent = next.current ?? (settledRead ? pending.target : "");
          const previousCurrent = agentCurrentRef.current;
          agentCurrentRef.current = next.current;
          if (
            next.current !== null &&
            (settledRead || (previousCurrent !== null && next.current !== previousCurrent))
          ) {
            setAgentError(false);
            setAgentNotice(null);
          }
          // 保留仍有效的未提交候选；新列表不含该候选时不得继续提交旧值。
          setAgentChoice((prev) =>
            settledRead ||
            prev === "" ||
            prev === previousCurrent ||
            !next.options.some((option) => option.id === prev)
              ? nextCurrent
              : prev
          );
        })
        .catch((err: unknown) => {
          if (!alive || seq !== agentFetchSeqRef.current || !agentReadAllowedRef.current) return;
          setFailedAgentReadScope(bindingScope);
          const status =
            typeof err === "object" && err !== null && "status" in err
              ? (err as { status?: unknown }).status
              : undefined;
          const code =
            typeof err === "object" && err !== null && "code" in err
              ? (err as { code?: unknown }).code
              : undefined;
          const transient = status === 503 || code === "OC_READ_BUSY";
          if (transient && attempt < retryDelaysMs.length) {
            // 瞬时 503 / OC_READ_BUSY：有限次退避重试，且期间保留已加载的 mode/model 视图，
            // 避免空闲会话因一次瞬时锁忙丢失模式切换与模型名直到手动刷新。
            retryTimer = setTimeout(() => {
              if (!alive || seq !== agentFetchSeqRef.current || !agentReadAllowedRef.current)
                return;
              runFetch(attempt + 1);
            }, retryDelaysMs[attempt]);
            return;
          }
          const pending = pendingAgentSwitchReadRef.current;
          if (pending?.binding === readBinding && pending.epoch === agentActionEpochRef.current) {
            setAgentReadStale(true);
          } else if (!transient) {
            setAgentRead(null);
          }
        });
    };
    runFetch(0);
    return () => {
      alive = false;
      if (retryTimer !== null) clearTimeout(retryTimer);
    };
  }, [
    owned,
    readOnlyNative,
    sessionId,
    view,
    readBinding,
    agentViewApplicable,
    windowWriteBlocked,
    agentReadScope,
    windowIdentity,
    bindingScope,
  ]);
  useEffect(() => {
    const pending = pendingAgentSwitchReadRef.current;
    if (
      readFailed &&
      pending?.binding === readBinding &&
      pending.epoch === agentActionEpochRef.current
    ) {
      setAgentReadStale(true);
    }
  }, [readFailed, readBinding]);
  const sendDecision = view?.operationDecisions?.send;
  const sendState = operationState(sendDecision, owned && view !== null, writeGateOpen);
  const sendAllowed = sendState === "enabled";
  /** 附件入口（选文件/上传）可用态 = 附件独立子能力 ∧ 公共写门 ∧ 文字通道存在。
   *  不支持/未知/不适用时隐藏；临时受阻时置灰。 */
  const attachmentsDecision = view?.operationDecisions?.attachments;
  const attachmentsState = operationState(
    attachmentsDecision,
    owned && view !== null && attachmentsEnabled && sendState !== "hidden",
    writeGateOpen
  );
  const attachmentsAllowed = attachmentsState === "enabled";
  const attachmentEntryAllowed = attachmentsAllowed;
  /** 2026-11-22 用户口径：运行中发送键**就地**变停止键（不再有常驻插队按钮，
   *  也不再有暂停框）。会话级停止能力/写门/未决动作单飞闸统一由下方 `stopAvailable`
   *  判定——渲染与点击共用同一个判据，避免出现「可见但点不动」的停止键。 */
  const retractAllowed =
    owned &&
    view !== null &&
    operationState(view.operationDecisions?.retract, true, true) === "enabled";
  /** 发送能力的受控原因词（H05：门码在此出现时必须走本地化文案，机器串不上屏）。 */
  const sendReasonCode = sendDecision?.reasonCode ?? view?.capabilities.send?.reasonCode ?? null;
  /** R3/H05 会话级绑定门的在场条件（原内联表达式提为单点）：门在场且原因是归属族时，
   *  发送阻断行不得重复解释同一事实——同一阻断同屏只允许一处说明。 */
  const bindingGateVisible =
    bindingRequired &&
    !bindingBound &&
    (identityRefused || (view?.serviceUrl !== undefined && view?.directory !== undefined));
  const sendBlockedDuplicatedByGate =
    !sharedWindowScope && bindingGateVisible && isOwnershipRefusalCode(sendReasonCode);
  // 新读失败仍可保留正文，但诊断仅使用这次错误给出的阶段，缺项不借用旧成功。
  const baseConnectivityStages =
    currentFailure && !currentFailure.busy
      ? apiErrorConnectivityStages(currentFailure.error)
      : readFailed || windowWriteBlocked
        ? []
        : readConnectivityStages(view?.connectivityStages);
  const activeConnectivityStages = (() => {
    if (actionConnectivity === null || actionConnectivity.base !== connectivityBase) {
      return baseConnectivityStages;
    }
    const { s8 } = actionConnectivity;
    if (!s8)
      return baseConnectivityStages.filter((stage) => stage.id !== "S8" || stage.status === "idle");
    const hasS8 = baseConnectivityStages.some((stage) => stage.id === "S8");
    if (!hasS8) return [...baseConnectivityStages, s8];
    // 只要仍在同一基线视图/错误上，无论原 S8 是 idle/ok/fail/pending，都立即覆盖为最新动作 S8；
    // 一旦新的 /view 响应到达（baseView 或 baseError 变化），自动回退到服务端权威 S8。
    return baseConnectivityStages.map((stage) => (stage.id === "S8" ? s8 : stage));
  })();
  const s6KeyUnavailable = activeConnectivityStages.some(
    (stage) => stage.id === "S6" && stage.reasonCode === "OC_BINDING_KEY_UNAVAILABLE"
  );
  /** R3-slim：健康会话不挂任何连接诊断外框。只有「确实有诊断价值」时才出现紧凑入口：
   *  绑定未确认（含身份拒绝）、未认领/被拒（可重选）、存在连接诊断阶段、或能力告警与交回入口。
   *  正常会话打开后无公告、无空详情框。 */
  const physicalEvidence = view?.admissionEvidence ?? view?.windowsAdmissionEvidence;
  const hasDiagnostics =
    bindingRequired ||
    !owned ||
    (view?.routeReasonCode !== undefined && view?.routeReasonCode !== null) ||
    routeReason !== null ||
    view?.windowsAdmissionEvidence != null ||
    view?.admissionEvidence != null ||
    view?.macosAdmissionEvidence != null ||
    activeConnectivityStages.length > 0 ||
    s6KeyUnavailable ||
    allowLegacy;
  /** 发送阻断行的文案（单点）：受控码先走本地化映射（含归属族门码专属短语）；
   *  历史未登记（admissionRecorded=false）绝不作为拒绝或覆盖真实原因的依据。 */
  const sendBlockedCopy = (() => {
    if (sharedWindowScope) return i18n.t("mobile.openCodeNative.errors.windowScopeShared");
    if (view?.bindingRequired === false && sendReasonCode === "OC_INSTANCE_OWNERSHIP_UNVERIFIED") {
      const sendEvidence = physicalEvidence?.operations?.find(
        (operation) => operation.operation === "send"
      );
      if (sendEvidence?.contractSupported && !sendEvidence.allowed) {
        return i18n.t("mobile.openCodeNative.composer.sendNotAdmitted");
      }
      return i18n.t("mobile.openCodeNative.composer.capabilityBlockedGeneric");
    }
    const mapped = nativeErrorKey(sendReasonCode);
    if (mapped !== null) return i18n.t(mapped);
    if (sendReasonCode === null)
      return i18n.t("mobile.openCodeNative.composer.capabilityBlockedGeneric");
    return i18n.t("mobile.openCodeNative.composer.capabilityBlocked", { reason: sendReasonCode });
  })();
  /** 视图层「归属未证」族阻断码 → 队列写控件（重绑/恢复派发是真写）禁用：
   *  路由级码优先（既有 B1 语义），能力表带归属/门族码时同样传导。
   *  本地安全操作（暂停/撤回）不受影响；既有未决动作的只读核对不受影响。 */
  const viewWriteBlockedCode = isOwnershipRefusalCode(view?.routeReasonCode)
    ? (view?.routeReasonCode ?? null)
    : !sendAllowed && isOwnershipRefusalCode(sendReasonCode)
      ? sendReasonCode
      : null;
  /** 整组答题能力（逐操作）：缺键 = 未判定 = 不可写（与后端 `operationDecisions`
   *  同口径）；只禁用本操作，不因 routeReasonCode 连带锁死面板。 */
  const answerAllowed =
    owned && operationState(view?.operationDecisions?.answer_group, true, true) === "enabled";
  /** 整组答题**挂卡**判据：能力放行时挂可写卡；只读展示面（归属未证/旧契约只读）
   *  仍挂卡以保留题干、草稿与题进度，写入口由 `writeBlocked` 按能力锁住。
   *  R3 复审 F1：绑定阻断**不**在挂卡判据里——同一表单的题卡保持挂载（草稿与题进度
   *  都在卡内状态，卸载重建会丢答案），只经 `writeBlocked` 锁写。 */
  const answerCardMounted =
    view !== null && (answerAllowed || readOnlyNative || (owned && physicalEvidence != null));
  /** 原生表单结果（R5b）：按官方 `metadata.tool` 归位到原对话。
   *
   *  关联判据（全部满足才挂，任何一条不满足都不挂——绝不把结果挂到另一组题上）：
   *  ① 结果带 `toolMessageId`，且该值命中本次投影的某条 assistant 记录（`messageIds`）；
   *  ② 该记录里**恰好一个** `question` 工具调用（多于一个时无法区分是哪一问，保守放弃）；
   *  ③ 结果 `sessionId` = 当前会话。
   *  以「消息 seq」为键：同一记录的 question 行渲染在该记录第一条消息下方。 */
  const questionResultsBySeq = (() => {
    const map = new Map<string, FormResultState[]>();
    if (view === null || view.sessionId !== sessionId) return map;
    const ids = view.messageIds ?? {};
    const callIds = view.toolCallIds ?? {};
    // 正式答案（随消息落盘）优先：表单作答后上游会删除表单，回读必然 404。
    // 这份记录刷新/历史/换会话后依旧可读，因此是结果展示的主来源。
    const official = view.questionAnswers ?? {};
    // ① 先登记「本次窗口里确实存在的 question 调用」为合法归位键（空桶）。
    //    只登记键、不写内容——这一轮若把已有内容重置成空数组，正式答案就会被抹掉
    //    （实机复验发现：数据全对、DOM 一行不显示，根因就是这里的顺序）。
    for (const message of view.messages) {
      if (message.kind !== "tool-call" || message.toolName !== "question") continue;
      const callId = callIds[String(message.seq)];
      const messageId = ids[String(message.seq)];
      if (!callId || !messageId) continue;
      map.set(`${messageId}:${callId}`, []);
    }
    // ② 正式答案（随消息落盘）优先：表单作答后上游会删除表单，回读必然 404。
    //    这份记录刷新/历史/换会话后依旧可读，因此是结果展示的主来源。
    for (const message of view.messages) {
      if (message.kind !== "tool-call" || message.toolName !== "question") continue;
      const callId = callIds[String(message.seq)];
      const messageId = ids[String(message.seq)];
      const answers = official[String(message.seq)];
      if (!callId || !messageId || !answers || answers.length === 0) continue;
      map.set(`${messageId}:${callId}`, [
        {
          kind: "ok",
          result: {
            formId: "",
            sessionId,
            status: "answered",
            answers: {},
            readableAnswers: answers,
          },
        },
      ]);
    }
    for (const [formId, state] of Object.entries(formResults)) {
      if (state.kind !== "ok" || state.result.formId !== formId) continue;
      if (state.result.sessionId !== sessionId) continue;
      const messageId = state.result.toolMessageId;
      const callId = state.result.toolCallId;
      if (!messageId || !callId) continue;
      const key = `${messageId}:${callId}`;
      const bucket = map.get(key);
      if (bucket === undefined) continue; // 该调用不在本次窗口 / 不是 question：不挂
      map.set(key, [...bucket, state]);
    }
    return map;
  })();
  /** **未收敛的恢复锚 = 锁写判据**（R-1）：判据只看锚本身。
   *
   *  锚的生命周期是唯一真相：点击发送即落锚；只有**终态结论**（confirmed / settled /
   *  not_sent / not_accepted）或用户**显式放弃**才清锚。核对失败（网络/5xx）与 404
   *  都**不清锚**——404 只表示「当前没查到」（首发仍可能在 reserve 之前），不是结论。
   *
   *  早期实现用 `receipt.kind === "unknown"` 参与判定：核对一失败就把回执改成
   *  `rejected`，于是锚还活着却既不算「未收敛」（发送键被放回）又被渲染门挡住
   *  （面板不可见）——正是 F2 要关掉的隐式重发路径。 */
  const unresolved = anchor !== null;
  const hasAttachments = attachments.length > 0;
  const previousDispatch = usePreviousDispatch(
    view,
    Boolean(
      windowIdentity &&
      readBinding &&
      writeGateOpen &&
      sendAllowed &&
      !unresolved &&
      !sending &&
      !stopping &&
      !dispatchRefreshPending &&
      outboxControl?.readyDispatchView === view
    )
  );
  // 明确确认的新消息必须能当场认领。选择原项和忙时入队沿用各自条件。
  const previousFifoBlocked = Boolean(previousDispatch?.revision && outboxControl?.fifoPending);
  const canSend =
    !previousFifoBlocked &&
    !sendCleanupPending &&
    !dispatchRefreshPending &&
    (!previousDispatch || Boolean(previousDispatch.revision)) &&
    writeGateOpen &&
    sendAllowed &&
    (!hasAttachments || attachmentsAllowed) &&
    !sending &&
    !stopping &&
    !uploading &&
    !uploadFailed &&
    !unresolved &&
    view !== null &&
    (draft.trim().length > 0 || readyAttachmentRefs.length > 0);

  /** **已证受理**（N4）：`acknowledged` 且带精确 nativeId（后端在精确 inbox id 命中时
   *  才返回该形态）。缺 nativeId 的 acknowledged 一律保守按「结果未知」处理。 */
  const isProvenAcknowledged = (action: ActionView): boolean =>
    action.state === "acknowledged" &&
    typeof action.nativeId === "string" &&
    action.nativeId.trim() !== "";

  /** 结论落地（发送与核对共用）：按状态收敛回执槽 + 恢复锚；**永不重发**。
   *  `intent` 只来自「发送」那一帧（核对路径为 null ⇒ 绝不动草稿/附件）：
   *  - **只有 confirmed / settled** 才清草稿，且只在草稿仍是点击时那一份时才清；
   *  - 附件同理只清**属于本次意图**的那些（发送在途新加的附件保留，M8）。
   *
   *  N4：已证受理（acknowledged+nativeId）解除**本条**的 Unknown 发送锚
   *  （锚只保护它自己那条），转成锚列表的 `send` 行（只读核对入口）；
   *  已证受理在当前有效绑定上允许新意图，冻结稿按「已接收的那份」消费。 */
  /** 冻结稿身份（actionId → 本页发起的那一次发送）：核对可能在发送回执之后才拿到结论，
   *  那时必须按**原 action ID** 消费原稿与原附件——否则已确认收到的正文仍留在输入区，
   *  用户一点发送就会用新 action ID 再投一次（D-1 禁止的重复发送）。只在内存，不落盘。 */
  const pendingIntentsRef = useRef(new Map<string, SendIntent>());

  const settle = useCallback(
    (actionId: string, action: ActionView, intent: SendIntent | null) => {
      const currentAnchor = readAnchor(sessionId, windowIdentity);
      if (currentAnchor !== actionId || action.actionId !== actionId) return;
      if (isConclusiveAction(action) || isUserAbandoned(action))
        removeConcludedAnchor(sessionId, actionId);
      if (isUserAbandoned(action)) {
        writeAnchor(sessionId, null, windowIdentity);
        setAnchor(null);
        setReceipt({ kind: "abandoned" });
        pendingIntentsRef.current.delete(actionId);
        return;
      }
      const conclusive = isConclusiveAction(action) || action.state === "queued";
      const provenAcknowledged = isProvenAcknowledged(action);
      if (conclusive) {
        writeAnchor(sessionId, null, windowIdentity);
        setAnchor((current) => (current === actionId ? null : current));
      } else if (provenAcknowledged) {
        // 先持久化已受理锚，再解除原发送锚；写入失败时保留原核对入口。
        if (
          addActionAnchor(sessionId, {
            actionId,
            kind: "send",
            targetId: sessionId,
            windowIdentity,
          })
        ) {
          writeAnchor(sessionId, null, windowIdentity);
          setAnchor((current) => (current === actionId ? null : current));
        }
      } else {
        writeAnchor(sessionId, actionId, windowIdentity);
        setAnchor(actionId);
      }
      switch (action.state) {
        case "queued":
          setReceipt({ kind: "queued" });
          break;
        case "acknowledged":
          if (provenAcknowledged) setReceipt({ kind: "acknowledged" });
          else setReceipt({ kind: "unknown", actionId }); // 缺精确 id：保守按未知
          break;
        case "confirmed":
          setReceipt({ kind: "confirmed" });
          break;
        case "settled":
          setReceipt({ kind: "settled" });
          break;
        case "not_sent":
          if (action.reasonCode === "unverifiable_generation")
            setReceipt({ kind: "unknownClosed" });
          else if (action.reasonCode) setReceipt({ kind: "notSent", code: action.reasonCode });
          else setReceipt({ kind: "unknown", actionId });
          break;
        case "not_accepted":
          setReceipt({ kind: "notAccepted", code: action.reasonCode ?? null });
          break;
        case "unknown_confirmed":
          // patch3 D2：用户显式确认过终态未知的归档态（核对收敛回读命中时如实呈现）
          setReceipt({ kind: "unknownConfirmed" });
          break;
        default:
          // dispatching / unconfirmed：结果未确认，都要核对，不重发
          setReceipt({ kind: "unknown", actionId });
          break;
      }
      // 内容冻结：queued / 已证受理 = 已持久接收，或 confirmed / settled 时消费本次冻结稿。
      // `intent` 为 null（只读核对路径）时按 actionId 取回原冻结意图——核对证实「已收到」
      // 与发送回执证实同等效力：正文已被接收，就不能再作为新意图发一次。
      const frozen = intent ?? pendingIntentsRef.current.get(actionId) ?? null;
      if (
        frozen !== null &&
        (action.state === "queued" ||
          action.state === "confirmed" ||
          action.state === "settled" ||
          provenAcknowledged)
      ) {
        if (draftRevision.current === frozen.draftRevision) setDraft("");
        for (const id of frozen.attachmentIds) attachmentBudget.current.delete(id);
        const sent = new Set(frozen.attachmentIds);
        setAttachments((prev) => prev.filter((a) => !sent.has(a.id)));
        pendingIntentsRef.current.delete(actionId);
      } else if (conclusive && frozen !== null) {
        // 已证零写出（not_sent / not_accepted）：正文从未被接收，草稿必须留在输入区，
        // 但冻结身份到此结束（下一次发送是全新 action ID）。
        pendingIntentsRef.current.delete(actionId);
      }
    },
    [sessionId, windowIdentity, removeConcludedAnchor]
  );

  /** 旧目标回执只收敛原 actionId，不修改当前目标的回执、草稿或附件。
   *  N4：已证受理同样解除旧锚并留下 send 核对行（锚在旧目标自己的会话里）。 */
  const settleDetachedSend = useCallback(
    (actionId: string, action: ActionView) => {
      const provenAcknowledged = isProvenAcknowledged(action);
      if (
        (isConclusiveAction(action) ||
          isUserAbandoned(action) ||
          action.state === "queued" ||
          provenAcknowledged) &&
        readAnchor(sessionId, windowIdentity) === actionId
      ) {
        if (
          provenAcknowledged &&
          !addActionAnchor(sessionId, {
            actionId,
            kind: "send",
            targetId: sessionId,
            windowIdentity,
          })
        )
          return;
        if (isConclusiveAction(action) || isUserAbandoned(action))
          removeConcludedAnchor(sessionId, actionId);
        const received =
          action.state === "queued" ||
          action.state === "confirmed" ||
          action.state === "settled" ||
          provenAcknowledged;
        const frozen = pendingIntentsRef.current.get(actionId);
        if (received && frozen && sessionIdRef.current === sessionId) {
          if (draftRevision.current === frozen.draftRevision) setDraft("");
          const sent = new Set(frozen.attachmentIds);
          for (const [binding, saved] of attachmentDrafts.current) {
            attachmentDrafts.current.set(binding, {
              items: saved.items.filter((item) => !sent.has(item.id)),
              budget: new Map([...saved.budget].filter(([id]) => !sent.has(id))),
            });
          }
          for (const id of sent) attachmentBudget.current.delete(id);
          setAttachments((previous) => previous.filter((item) => !sent.has(item.id)));
          pendingIntentsRef.current.delete(actionId);
        }
        writeAnchor(sessionId, null, windowIdentity);
        if (sessionIdRef.current === sessionId)
          setAnchor((current) => (current === actionId ? null : current));
      }
    },
    [sessionId, windowIdentity, removeConcludedAnchor]
  );

  /** 发送（唯一写入口；一次用户动作 = 一个 actionId = 最多一次派发）。
   *  投递方式（queue/steer）是**本次点击的参数**而非驻留 state（H08 D3）：回调里不存在
   *  可过期的投递闭包，UI 上的动作与载荷逐字一致；插队没有「选择」，只有「点击」。 */
  const handleSend = useCallback(
    async (delivery: DeliveryKind) => {
      if (!canSend || view === null || sendingRef.current || stoppingRef.current) return;
      if (readyAttachmentRefs.length > 0 && !attachmentsAllowed) return;
      const frozenText = draft;
      // 点击即冻结本次提交引用（objectId 优先、path 回退）：发送在途新加的附件不属于本次意图。
      const frozenAttachmentRefs = readyAttachmentRefs.slice();
      const intent: SendIntent = {
        draftRevision: draftRevision.current,
        attachmentIds: attachments.filter((a) => a.status === "ready").map((a) => a.id),
      };
      const actionBinding = view.bindingToken;
      const frozenCapabilityRevision = view.capabilityRevision ?? undefined;
      const bindingEpoch = sendBindingEpochRef.current;
      const previousRevision = previousDispatch?.revision;
      if (
        previousDispatch &&
        (delivery !== "queue" ||
          !previousDispatch.confirm(
            i18n.t("mobile.openCodeNative.previous.confirmSend", {
              count: frozenAttachmentRefs.length,
            })
          ) ||
          draftRevision.current !== intent.draftRevision ||
          sendingRef.current ||
          stoppingRef.current ||
          sendBindingEpochRef.current !== bindingEpoch)
      )
        return;
      sendingRef.current = true;
      const actionId = newNativeActionId();
      const abortController = new AbortController();
      sendAbortRef.current = abortController;
      sendAnchorBindingRef.current = actionBinding;
      const myEpoch = (sendEpochRef.current += 1);
      setSending(true);
      setReceipt(null);
      setVerifyFailed(false);
      setVerifyMissing(false);
      setVerifyErrorCode(null);
      // 发送前同步检查原锚；读不到或已有锚均不能覆盖。
      let storageAvailable: boolean;
      try {
        const key = anchorKey(sessionId, windowIdentity);
        storageAvailable =
          !!globalThis.sessionStorage &&
          globalThis.sessionStorage.getItem(key) === null &&
          !readAnchor(sessionId, windowIdentity);
      } catch {
        storageAvailable = false;
      }
      if (!storageAvailable) {
        sendingRef.current = false;
        setSending(false);
        setReceipt({
          kind: "rejected",
          text: i18n.t("mobile.openCodeNative.receipt.storageUnavailable"),
        });
        return;
      }
      // 冻结稿身份只在内存（actionId → 正文/附件 id）：核对拿到结论时据此消费原稿。
      pendingIntentsRef.current.set(actionId, intent);
      // 恢复锚：点击即落，只有 actionId（绝不写正文/答案）
      if (!writeAnchor(sessionId, actionId, windowIdentity)) {
        writeAnchor(sessionId, null, windowIdentity);
        pendingIntentsRef.current.delete(actionId);
        sendingRef.current = false;
        setSending(false);
        setReceipt({
          kind: "rejected",
          text: i18n.t("mobile.openCodeNative.receipt.storageUnavailable"),
        });
        return;
      }
      setAnchor(actionId);
      trackFirstReceipt("send", actionId);
      const recordActionConnectivity = beginActionConnectivity();
      try {
        const action = await submitOpenCodeAction(
          {
            actionId,
            sessionId,
            bindingToken: view.bindingToken,
            operation: {
              kind: "send",
              text: frozenText,
              attachmentPaths: frozenAttachmentRefs,
              delivery,
              clientMessageId: clientMessageIdOf(actionId),
            },
          },
          undefined,
          abortController.signal,
          windowIdentity,
          frozenCapabilityRevision,
          undefined,
          undefined,
          previousRevision
        );
        if (sendEpochRef.current !== myEpoch) return; // 迟到回执：不覆盖新动作

        recordActionConnectivity(action.connectivityStages);
        if (
          stopReceiptRef.current !== null &&
          (stopReceiptRef.current.kind !== "unknown" ||
            !hasUnresolvedAction(sessionId, "stop", sessionId, view.bindingToken, windowIdentity))
        ) {
          clearStopReceipt();
        }
        if (
          readBindingRef.current !== actionBinding ||
          (sendBindingEpochRef.current !== bindingEpoch && !continuedReceipt("send", actionId))
        ) {
          settleDetachedSend(actionId, action);
          return;
        }
        settle(actionId, action, intent);
        if (previousRevision) refreshPreviousDispatch();
      } catch (e) {
        if (sendEpochRef.current !== myEpoch) return;
        const err = e instanceof ApiError ? e : new ApiError(null, String(e));
        recordActionConnectivity(apiErrorConnectivityStages(err));
        const code = nativeErrorCode(err);
        // 仅携前序修订的新正文会在认领前返回此确定拒绝，其他操作不可据此清锚。
        const fifoRefusal = previousRevision && err.status === 409 && code === "OC_OUTBOX_PENDING";
        if (
          readBindingRef.current !== actionBinding ||
          (sendBindingEpochRef.current !== bindingEpoch && !continuedReceipt("send", actionId))
        ) {
          if (
            err.status !== null &&
            (isDefiniteRefusal(code) || fifoRefusal) &&
            readAnchor(sessionId, windowIdentity) === actionId
          ) {
            writeAnchor(sessionId, null, windowIdentity);
            setAnchor((current) => (current === actionId ? null : current));
          }
          return;
        }
        if (err.status !== null && (isDefiniteRefusal(code) || fifoRefusal)) {
          // 派发前受控拒绝（集合一）：后端在写出之前就拒了 —— 确定零写出，锚无意义
          pendingIntentsRef.current.delete(actionId);
          writeAnchor(sessionId, null, windowIdentity);
          setAnchor(null);
          // G4 patch7：拒绝码随槽留存——绑定死亡族（F5 实录：钉窗退出后重读重建
          // 不了绑定）据此挂「重新选择当前目标」入口；其余码不挂，文案不变。
          // 修订号陈旧（revision stale）不是绑定死亡，不得触发 bindingDeadReceipt 或锁 writeGateOpen。
          const staleConfirmation =
            previousRevision &&
            err.status === 409 &&
            (code === "OC_ACTION_CONFLICT" || code === "OC_BINDING_STALE");
          const revisionStale = fifoRefusal || staleConfirmation || isRevisionStaleError(err);
          setReceipt({
            kind: "rejected",
            text: fifoRefusal
              ? i18n.t("mobile.openCodeNative.previous.fifo")
              : staleConfirmation
                ? i18n.t("mobile.openCodeNative.previous.stale")
                : errorCopy(err),
            code: revisionStale ? null : code,
          });
          if (fifoRefusal || staleConfirmation) {
            refreshPreviousDispatch();
          } else if (revisionStale) {
            refresh();
          } else {
            recordBindingRefusal(code);
          }
          return;
        }
        // 其余一律按**结局未知**（网络层异常、传输/服务/响应类 409、未收录码）：
        // 服务端账本对这些也记 Unconfirmed，锚必须留着，锁不能解除（R-1①）
        setReceipt({ kind: "unknown", actionId, code });
      } finally {
        if (sendEpochRef.current === myEpoch) {
          sendingRef.current = false;
          setSending(false);
        }
      }
    },
    [
      attachments,
      attachmentsAllowed,
      previousDispatch,
      refreshPreviousDispatch,
      beginActionConnectivity,
      refresh,
      canSend,
      clearStopReceipt,
      draft,
      readyAttachmentRefs,
      recordBindingRefusal,
      sessionId,
      settle,
      settleDetachedSend,
      trackFirstReceipt,
      continuedReceipt,
      view,
      windowIdentity,
    ]
  );

  /** 只读核对（**不是重发**）：结果按权威账本收敛。
   *  代际闸（M10）：核对发起后若已开始新的发送/放弃，旧动作的回执不得覆盖新槽位与新锚。 */
  const handleVerify = useCallback(
    async (actionId: string) => {
      if (verifyingRef.current) return;
      verifyingRef.current = true;
      const myEpoch = sendEpochRef.current;
      const bindingEpoch = sendBindingEpochRef.current;
      setVerifying(true);
      try {
        const action = await verifyOpenCodeActionWithTimeout(actionId);
        if (sendEpochRef.current !== myEpoch) return; // 旧动作的核对：作废
        // 仅同页同号的核对可以跨过首次建行，真实换绑仍不触碰新目标。
        if (sendBindingEpochRef.current !== bindingEpoch && !continuedReceipt("send", actionId))
          return;
        setVerifyFailed(false);
        setVerifyMissing(false);
        setVerifyErrorCode(null);
        if (
          sendAnchorBindingRef.current !== null &&
          sendAnchorBindingRef.current !== readBindingRef.current
        ) {
          settleDetachedSend(actionId, action);
        } else {
          settle(actionId, action, null); // 只按同号冻结意图消费已确认的原稿
        }
      } catch (e) {
        if (sendEpochRef.current !== myEpoch || sendBindingEpochRef.current !== bindingEpoch)
          return;
        const err = e instanceof ApiError ? e : new ApiError(null, String(e));
        // 锚与「未确认」一律保留：404 也只表示当前没查到（首次派发可能仍在 reserve
        // 之前，账本行还没建立）。绝不把 404 折成「零写出」而解锁发送。
        const missing = err.status === 404;
        setVerifyMissing(missing);
        setVerifyFailed(!missing);
        setVerifyErrorCode(
          missing ? null : isAbortError(e) ? "OC_TRANSPORT_TIMEOUT" : nativeErrorCode(err)
        );
      } finally {
        verifyingRef.current = false;
        setVerifying(false);
      }
    },
    [settle, settleDetachedSend, continuedReceipt]
  );

  // 重新挂载时只按原 ID 读取一次；绑定变化后不把旧动作归到新目标。
  const recoveryAttemptRef = useRef<string | null>(null);
  const mountedRecoveryAnchor = useMemo(
    () => readAnchor(sessionId, windowIdentity),
    [sessionId, windowIdentity]
  );
  useEffect(() => {
    if (view?.sessionId !== sessionId) return;
    const actionId = mountedRecoveryAnchor;
    if (!actionId || readAnchor(sessionId, windowIdentity) !== actionId) return;
    const scope = JSON.stringify([sessionId, windowIdentity, actionId]);
    if (recoveryAttemptRef.current === scope) return;
    recoveryAttemptRef.current = scope;
    const epoch = sendEpochRef.current;
    const bindingEpoch = sendBindingEpochRef.current;
    let active = true;
    void verifyOpenCodeActionWithTimeout(actionId)
      .then((action) => {
        if (
          !active ||
          sendEpochRef.current !== epoch ||
          sendBindingEpochRef.current !== bindingEpoch ||
          readAnchor(sessionId, windowIdentity) !== actionId
        )
          return;
        settle(actionId, action, null);
      })
      .catch(() => {});
    return () => {
      active = false;
    };
  }, [
    mountedRecoveryAnchor,
    sessionId,
    settle,
    view?.bindingToken,
    view?.sessionId,
    windowIdentity,
  ]);

  // 放弃也要核实原动作。未命中本端账本的受控 404 才是孤儿锚。
  const [abandonFailed, setAbandonFailed] = useState<string | null>(null);
  const abandoning = useRef<string | null>(null);
  const handleAbandon = useCallback(async () => {
    const id = readAnchor(sessionId, windowIdentity);
    if (!id || sendingRef.current || abandoning.current === id) return;
    const epoch = ++sendEpochRef.current;
    const bindingEpoch = sendBindingEpochRef.current;
    const current = () =>
      epoch === sendEpochRef.current &&
      bindingEpoch === sendBindingEpochRef.current &&
      readAnchor(sessionId, windowIdentity) === id;
    abandoning.current = id;
    setAbandonFailed(null);
    try {
      const action = await abandonUnconfirmedOpenCodeAction(id);
      if (!current()) return;
      if (isConclusiveAction(action) && action.reasonCode !== "user_abandoned") {
        settle(id, action, null);
        refresh();
        return;
      }
      if (!isUserAbandoned(action) && !(action.state === "not_sent" && !!action.reasonCode)) {
        setAbandonFailed(id);
        return;
      }
    } catch (error) {
      if (!current()) return;
      if (!(
        error instanceof ApiError &&
        error.status === 404 &&
        nativeErrorCode(error) === "OC_ACTION_NOT_FOUND"
      )) {
        setAbandonFailed(id);
        return;
      }
    } finally {
      if (abandoning.current === id) abandoning.current = null;
    }
    if (!current()) return;
    pendingIntentsRef.current.delete(id);
    removeConcludedAnchor(sessionId, id);
    writeAnchor(sessionId, null, windowIdentity);
    setAnchor(null);
    sendAnchorBindingRef.current = null;
    setVerifyFailed(false);
    setVerifyMissing(false);
    setVerifyErrorCode(null);
    setReceipt({ kind: "abandoned" });
    refresh();
  }, [refresh, sessionId, settle, windowIdentity, removeConcludedAnchor]);

  const actionAnchors = anchorRows.sessionId === sessionId ? anchorRows.rows : [];
  const localRetractAnchor = (item: InboxView) =>
    view
      ? findUnresolvedAction(sessionId, "retract", item.id, view.bindingToken, windowIdentity)
      : undefined;
  // 独立写后读可能先于面板刷新看到首次建行。旧修订不能再授权下一次点击。
  const [retiredInboxScope, setRetiredInboxScope] = useState<string | null>(null);
  const inboxScope = JSON.stringify([bindingScope, view?.capabilityRevision, pairingEpoch]);
  const inboxViewStale = windowWriteBlocked || viewPairingEpoch === undefined;

  // 本地锚与 J2 逐窗列表共同驱动原因和点击闸。列表未提供原项时只认服务给出的逐项屏障。
  const inboxBlock = (item: InboxView): string | null => {
    if (!view) return i18n.t("mobile.openCodeNative.inbox.unavailable");
    const pending =
      localRetractAnchor(item) ||
      actionAnchors.some(
        (row) => !row.targetId && row.operation === "retract" && row.ledger?.nativeId === item.id
      );
    if (pending || item.retractBlock === "own_pending")
      return i18n.t("mobile.openCodeNative.inbox.ownPending");
    if (item.retractBlock === "other_pending")
      return i18n.t("mobile.openCodeNative.inbox.otherPending");
    if (item.retractBlock === "revoked_pending")
      return i18n.t("mobile.openCodeNative.inbox.revokedPending");
    if (inboxViewStale || retiredInboxScope === inboxScope)
      return i18n.t(
        windowDetached
          ? "mobile.openCodeNative.inbox.detached"
          : "mobile.openCodeNative.inbox.refreshRequired"
      );
    if (!retractAllowed || !writeGateOpen) {
      const reason =
        view.operationDecisions?.retract?.reasonCode ?? view.capabilities.retract?.reasonCode;
      return reason
        ? i18n.t("mobile.openCodeNative.inbox.retractBlocked", { reason })
        : i18n.t("mobile.openCodeNative.inbox.retractBlockedGeneric");
    }
    if (
      item.retractBlock !== undefined ||
      view.inboxUnavailable ||
      !nonBlankInboxField(item.id) ||
      !nonBlankInboxField(item.objectRevision) ||
      !nonBlankInboxField(view.capabilityRevision)
    )
      return i18n.t("mobile.openCodeNative.inbox.unavailable");
    if (retractingId && retractingId !== item.id) return i18n.t("mobile.openCodeNative.inbox.busy");
    return null;
  };
  // 同 ID 的替换行后来即使再次消失，也不能恢复原来的取稿意图。
  const activeInboxEdit = useRef<InboxView | null>(null);
  // 只保留在内存中的本次取稿。正式账本按原 ID 核对，不能从 F5 或其它动作复活。
  const inboxSelectionEpoch = useRef(0);
  const invalidateRouteSelection = () => {
    firstReceipts.current.clear();
    inboxSelectionEpoch.current += 1;
    if (firstInboxEdit.current) activeInboxEdit.current = null;
    firstInboxEdit.current = null;
  };
  const currentInboxBlock = useRef(inboxBlock);
  // 失联再恢复或重新配对，即使绑定字面值相同，也不再接收上次取稿。
  useLayoutEffect(() => {
    retractEpochRef.current += 1;
    activeInboxEdit.current = null;
    retractingRef.current = false;
    setRetractingId(null);
    setRetractNotes({});
    setReEditNotice(null);
  }, [windowDetached, windowReadEpoch, pairingEpoch]);
  useLayoutEffect(() => {
    currentInboxBlock.current = inboxBlock;
  });
  useLayoutEffect(() => {
    if (inboxViewStale || inboxReadRefused(error)) activeInboxEdit.current = null;
    const first = firstInboxEdit.current;
    if (first) {
      // 全局代际闸已按原规则处理版本变化。只允许本次已发出的原项在首次建行后继续等回执。
      const adopt =
        view &&
        first.epoch + 1 === retractEpochRef.current &&
        !first.adopted &&
        view.routeVersion === 1;
      if (
        !view ||
        activeInboxEdit.current !== first.item ||
        fromAnotherInboxTarget(first, view, windowIdentity, frozenHostId) ||
        (!adopt &&
          (first.epoch !== retractEpochRef.current ||
            view.routeVersion !== (first.adopted ? 1 : null)))
      ) {
        firstInboxEdit.current = null;
        activeInboxEdit.current = null;
      } else if (adopt) {
        first.adopted = true;
        first.epoch = retractEpochRef.current;
        retractingRef.current = true;
        setRetractingId(first.item.id);
      }
    }
    const original = activeInboxEdit.current;
    const current = original && view?.inbox.find((entry) => entry.id === original.id);
    if (
      original &&
      current &&
      (current.objectRevision !== original.objectRevision ||
        current.text !== original.text ||
        current.delivery !== original.delivery ||
        current.state !== original.state ||
        current.attachmentCount !== original.attachmentCount)
    )
      activeInboxEdit.current = null;
  }, [inboxViewStale, error, view, windowIdentity, frozenHostId]);

  /** 插队（原生 PATCH）：把已在 OpenCode 队列里的 queue 项改成 steer，由上游在当前回合
   *  交付并打断。**只发一次 PATCH，不重发正文**；回执未知时只读核对、不自动重发。 */
  const handlePromote = useCallback(
    async (itemId: string, objectRevision?: string | null) => {
      if (!SHOW_OPENCODE_STEER_CONTROLS) return;
      if (view === null || !writeGateOpen) return;
      if (operationState(view.operationDecisions?.promote_inbox, true, true) !== "enabled") return;
      if (hasUnresolvedAction(sessionId, "retract", itemId, view.bindingToken, windowIdentity))
        return;
      const actionBinding = view.bindingToken;
      const frozenCapabilityRevision = view.capabilityRevision ?? undefined;
      const frozenObjectRevision = objectRevision ?? undefined;
      const actionEpoch = retractEpochRef.current;
      const actionId = newNativeActionId();
      if (
        !addActionAnchor(sessionId, { actionId, kind: "retract", targetId: itemId, windowIdentity })
      ) {
        setRetractNotes((prev) => ({
          ...prev,
          [itemId]: { actionId, revision: objectRevision, kind: "storageUnavailable" },
        }));
        return;
      }
      rememberActionBinding(actionId, actionBinding);
      const recordActionConnectivity = beginActionConnectivity();
      try {
        const result = await submitOpenCodeAction(
          {
            actionId,
            sessionId,
            bindingToken: actionBinding,
            operation: { kind: "promote_inbox", itemId },
          },
          undefined,
          undefined,
          windowIdentity,
          frozenCapabilityRevision,
          frozenObjectRevision
        );
        // 已受理/已定案 ⇒ 无需保留核对锚；未知/派发中 ⇒ 保留锚，出口是只读核对。
        recordActionConnectivity(result.connectivityStages);
        if (isConclusiveAction(result) || result.state === "acknowledged") {
          removeConcludedAnchor(sessionId, actionId);
        }
      } catch (error) {
        if (error instanceof ApiError) {
          recordActionConnectivity(apiErrorConnectivityStages(error));
        }
        if (
          error instanceof ApiError &&
          error.status !== null &&
          isDefiniteRefusal(nativeErrorCode(error))
        ) {
          removeConcludedAnchor(sessionId, actionId);
        }
      } finally {
        if (retractEpochRef.current === actionEpoch) refresh();
      }
    },
    [
      refresh,
      sessionId,
      view,
      writeGateOpen,
      removeConcludedAnchor,
      windowIdentity,
      beginActionConnectivity,
    ]
  );

  /** 两种撤回都只提交一次。确认时冻结原窗、原条目与草稿，核对只持有原动作 ID。 */
  const handleInboxRetract = async (item: InboxView, edit: boolean) => {
    if (!view || retractingRef.current || inboxBlock(item) || (edit && !editableInboxItem(item)))
      return;
    const { id: itemId, text, objectRevision } = item;
    const { bindingToken, capabilityRevision } = view;
    const count = inboxAttachmentCount(item);
    const epoch = retractEpochRef.current;
    const selectionEpoch = inboxSelectionEpoch.current;
    let first: FirstInboxEdit | null = null;
    const draftVersion = draftRevision.current;
    const files = attachmentSnapshot.current;
    const stale = () =>
      (first?.epoch ?? epoch) !== retractEpochRef.current ||
      currentPairingEpoch() !== pairingEpoch ||
      readBindingRef.current !== bindingToken ||
      windowIdentityRef.current !== windowIdentity;
    const draftChanged = () =>
      draftRevision.current !== draftVersion || files !== attachmentSnapshot.current;
    const confirmOverwrite = edit && (draft.length > 0 || files.length > 0);
    if (count !== 0) {
      const warning =
        count === null
          ? i18n.t("mobile.openCodeNative.inbox.confirmUnknown")
          : edit
            ? i18n.t("mobile.openCodeNative.inbox.confirmTakeText", { n: count })
            : i18n.t("mobile.openCodeNative.inbox.confirmRemove", { n: count });
      if (!window.confirm(warning)) return;
    }
    if (
      confirmOverwrite &&
      !window.confirm(
        `${i18n.t("mobile.openCodeNative.outbox.reEditConfirmTitle")}
${i18n.t("mobile.openCodeNative.outbox.reEditConfirmBody")}`
      )
    )
      return;
    // 先让弹窗内触发的 React 更新落地，不能拿刷新后的行替换原点击。
    if (count !== 0 || confirmOverwrite) await Promise.resolve();
    if (stale() || retractingRef.current || selectionEpoch !== inboxSelectionEpoch.current) return;
    if (viewRef.current !== view || currentInboxBlock.current(item) || (edit && draftChanged())) {
      setReEditNotice(i18n.t("mobile.openCodeNative.inbox.changed"));
      return;
    }
    const actionId = newNativeActionId();
    retractingRef.current = true;
    setRetractingId(itemId);
    activeInboxEdit.current = edit ? item : null;
    setReEditNotice(null);
    try {
      if (
        !addActionAnchor(sessionId, { actionId, kind: "retract", targetId: itemId, windowIdentity })
      ) {
        setRetractNotes((prev) => ({
          ...prev,
          [itemId]: { actionId, revision: objectRevision, kind: "storageUnavailable" },
        }));
        setReEditNotice(i18n.t("mobile.openCodeNative.receipt.actionStorageUnavailable"));
        return;
      }
      rememberActionBinding(actionId, bindingToken);
      retireAbandonedNotice(itemId, actionId);
      if (
        edit &&
        view.routeVersion === null &&
        windowIdentity?.trim() &&
        frozenHostId.trim() &&
        currentConfirmedHostId() === frozenHostId &&
        !reselectingRef.current &&
        reselectCheckRef.current === null &&
        !reselectUnconfirmed &&
        item.retractReceiptAvailable === true &&
        count !== null &&
        item.objectRevision?.trim() &&
        isExclusivePhysicalInbox(view)
      ) {
        first = {
          actionId,
          item,
          view,
          windowIdentity,
          hostId: frozenHostId,
          pairingEpoch,
          epoch,
          adopted: false,
        };
      }
      firstInboxEdit.current = first;
      // 收到异常响应即撤销这一次取稿资格，原动作仍按 D25 核对与清锚。
      let draftReceiptTrusted = true;
      const checkDraftReceipt = (receipt: ActionView) => {
        if (
          receipt.actionId !== actionId ||
          (receipt.nativeId != null && receipt.nativeId !== itemId) ||
          (receipt.reasonCode != null && typeof receipt.reasonCode !== "string") ||
          inboxTargetRefused(receipt.reasonCode) ||
          !["dispatching", "unconfirmed", "acknowledged", "not_sent", "settled"].includes(
            receipt.state
          )
        )
          draftReceiptTrusted = false;
      };
      let result: ActionView | null = null;
      const recordActionConnectivity = beginActionConnectivity();
      try {
        result = await submitOpenCodeAction(
          { actionId, sessionId, bindingToken, operation: { kind: "retract", itemId } },
          undefined,
          undefined,
          windowIdentity,
          capabilityRevision ?? undefined,
          objectRevision ?? undefined,
          undefined,
          undefined,
          count !== null && count > 0 ? (objectRevision ?? undefined) : undefined
        );
        if (edit) checkDraftReceipt(result);
        if (!stale()) recordActionConnectivity(result.connectivityStages);
      } catch (error) {
        if (edit && !isInboxTransportFailure(error)) draftReceiptTrusted = false;
        if (error instanceof ApiError) {
          if (!stale()) recordActionConnectivity(apiErrorConnectivityStages(error));
          if (error.status !== null && isDefiniteRefusal(nativeErrorCode(error))) {
            removeConcludedAnchor(sessionId, actionId);
            if (!stale()) setReEditNotice(i18n.t("mobile.openCodeNative.inbox.rejected"));
            return;
          }
        }
      }
      // 通用核对可能先收口。只有正式取消可接续，迟到的矛盾终态或目标一律拒绝。
      const acceptConcurrentCancellation = () => {
        if (!draftReceiptTrusted || !first?.cancellation || firstInboxEdit.current !== first)
          return false;
        if (
          result &&
          (isUserAbandoned(result) ||
            (isConclusiveAction(result) &&
              !(result.state === "settled" && result.reasonCode === "inbox_cancelled")))
        )
          return false;
        result = first.cancellation;
        return true;
      };
      if (concludedActionIds.current.has(actionId) && !acceptConcurrentCancellation()) return;
      const settledByPost = result && (isConclusiveAction(result) || isUserAbandoned(result));
      if (settledByPost) removeConcludedAnchor(sessionId, actionId);
      const readObsolete = () =>
        stale() ||
        (!settledByPost &&
          concludedActionIds.current.has(actionId) &&
          !acceptConcurrentCancellation());
      const reportRefusedRead = () => {
        if (readObsolete()) return;
        if (!settledByPost && !first?.cancellation) {
          setReEditNotice({ actionId, text: i18n.t("mobile.openCodeNative.inbox.readRefused") });
        } else if (result?.state === "settled" && result.reasonCode === "inbox_cancelled") {
          setReEditNotice(
            edit
              ? i18n.t("mobile.openCodeNative.inbox.cancelledWithoutDraft")
              : i18n.t("mobile.openCodeNative.inbox.retracted")
          );
        } else if (
          result?.state === "settled" &&
          result.reasonCode === "delivered_before_retract"
        ) {
          setReEditNotice(i18n.t("mobile.openCodeNative.inbox.consumed"));
        } else {
          setReEditNotice(i18n.t("mobile.openCodeNative.inbox.closedWithoutDraft"));
        }
      };
      if (readObsolete()) return;
      let visible = false;
      let fresh: PublicNativeView | undefined;
      try {
        fresh = await fetchOpenCodeView(
          sessionId,
          AbortSignal.timeout(OPENCODE_VERIFY_TIMEOUT_MS),
          bindingToken,
          windowIdentity
        );
        if (!fresh || typeof fresh !== "object") {
          reportRefusedRead();
          return;
        }
      } catch (readError) {
        if (!isInboxTransportFailure(readError)) {
          reportRefusedRead();
          return;
        }
      }
      // 即使清锚或重选已终止取稿，独立读回仍可证明当前页面的旧版本已失效。
      if (
        fresh &&
        !stale() &&
        fresh.bindingToken === bindingToken &&
        fresh.sessionId === sessionId &&
        view.routeVersion === null &&
        fresh.routeVersion === 1
      )
        setRetiredInboxScope(inboxScope);
      if (readObsolete()) return;
      if (fresh) {
        if (fresh.bindingToken !== bindingToken || fresh.sessionId !== sessionId) {
          reportRefusedRead();
          return;
        }
        if (
          (fresh.routeVersion !== view.routeVersion &&
            !(first && firstInboxEdit.current === first && fresh.routeVersion === 1)) ||
          (first &&
            (fromAnotherInboxTarget(first, fresh, windowIdentity, frozenHostId) ||
              (first.adopted && fresh.routeVersion !== 1))) ||
          fresh.bindingRequired === true ||
          fresh.route === "legacy" ||
          !Array.isArray(fresh.inbox) ||
          !fresh.inbox.every(
            (entry) =>
              nonBlankInboxField(entry?.id) &&
              typeof entry.text === "string" &&
              (entry.delivery === "queue" || entry.delivery === "steer")
          )
        ) {
          reportRefusedRead();
          return;
        }
        const entry = fresh.inbox.find((candidate) => candidate.id === itemId);
        if (entry && entry.objectRevision && entry.objectRevision !== objectRevision) {
          // 新修订不能证明旧项仍在，也不能从旧项取稿。
          activeInboxEdit.current = null;
        } else if (entry) {
          visible = true;
          setRetractNotes((prev) => ({
            ...prev,
            [itemId]: { actionId, revision: objectRevision, kind: "stillThere" },
          }));
        }
      }
      if (readObsolete()) return;
      // verify 只核对原动作。即使关闭了自动核对，取得正式终态也须立即清对应锚。
      if (edit && !visible && !settledByPost && !first?.cancellation) {
        for (let attempt = 0; attempt < 3; attempt += 1) {
          await new Promise((resolve) => setTimeout(resolve, 400));
          if (stale()) return;
          if (concludedActionIds.current.has(actionId)) {
            if (!acceptConcurrentCancellation()) return;
            break;
          }
          try {
            result = await verifyOpenCodeActionWithTimeout(actionId);
            checkDraftReceipt(result);
          } catch (error) {
            if (!isInboxTransportFailure(error)) draftReceiptTrusted = false;
            // 单次读失败不构成结论，不补发撤回。
          }
          if (concludedActionIds.current.has(actionId)) {
            if (!acceptConcurrentCancellation()) return;
            break;
          }
          if (result && (isConclusiveAction(result) || isUserAbandoned(result))) {
            removeConcludedAnchor(sessionId, actionId);
            break;
          }
        }
      }
      if (stale()) return;
      if (result?.state === "settled" && result.reasonCode === "delivered_before_retract") {
        setReEditNotice(
          edit
            ? i18n.t("mobile.openCodeNative.outbox.reEditConsumed")
            : i18n.t("mobile.openCodeNative.inbox.consumed")
        );
      } else if (
        !visible &&
        result?.state === "settled" &&
        result.reasonCode === "inbox_cancelled"
      ) {
        if (
          !edit ||
          !draftReceiptTrusted ||
          activeInboxEdit.current !== item ||
          (first &&
            (firstInboxEdit.current !== first ||
              first.actionId !== result.actionId ||
              (result.nativeId != null && result.nativeId !== itemId) ||
              first.hostId !== currentConfirmedHostId()))
        ) {
          setReEditNotice(i18n.t("mobile.openCodeNative.inbox.retracted"));
        } else if (draftChanged()) {
          setReEditNotice(i18n.t("mobile.openCodeNative.outbox.reEditDraftConflict"));
        } else {
          draftRevision.current += 1;
          setDraft(text);
          nativeInputRef.current?.focus();
        }
      } else {
        setReEditNotice({
          actionId,
          text: i18n.t("mobile.openCodeNative.outbox.reEditRetractFailed"),
        });
      }
    } finally {
      if (firstInboxEdit.current === first) firstInboxEdit.current = null;
      if (!stale()) {
        activeInboxEdit.current = null;
        retractingRef.current = false;
        setRetractingId(null);
        refresh();
      }
    }
  };

  /** 本地待发项的「重新编辑」：面板做防覆盖确认并提出回填函数（子组件不直接改父状态）。
   *  回填函数在本地撤回确定受理后才调用；等待期间输入框被改过则放弃回填。 */
  const makeLocalDraftCommit = useCallback(
    (text: string): (() => void) | null => {
      if (draft.trim() !== "" || attachments.length > 0) {
        const proceed = window.confirm(
          `${i18n.t("mobile.openCodeNative.outbox.reEditConfirmTitle")}\n${i18n.t(
            "mobile.openCodeNative.outbox.reEditConfirmBody"
          )}`
        );
        if (!proceed) return null;
      }
      setReEditNotice(null);
      const revisionAtRequest = draftRevision.current;
      const originalAttachments = attachmentSnapshot.current;
      return () => {
        if (
          draftRevision.current !== revisionAtRequest ||
          attachmentSnapshot.current !== originalAttachments
        ) {
          setReEditNotice(i18n.t("mobile.openCodeNative.outbox.reEditDraftConflict"));
          return;
        }
        draftRevision.current += 1;
        setDraft(text);
        nativeInputRef.current?.focus();
      };
    },
    [draft, attachments.length]
  );

  /** 审批：点击决定 = 明确确认（不再弹二次确认）。一次点击 = 一个 actionId = 最多一次派发。
   *  结论只描述「已提交 / 已定案 / 未确认」，**从不**判断是哪一端先完成的。 */
  const handleDecide = useCallback(
    async (item: Extract<PendingView, { kind: "permission" }>, decision: DecisionWord) => {
      if (
        view === null ||
        view.route !== "opencode_native" ||
        !writeGateOpen ||
        hasUnresolvedAction(sessionId, "decide", item.id, view.bindingToken, windowIdentity)
      )
        return;
      // 能力门（缺键 = 未判定 = 不放行）：判定就地进行，回调依赖表因此只含 view。
      // always 单独走 permission_always——后端只放行子集时它绝不能搭 once 的车。
      const capability = decisionCapability(decision);
      if (
        !item.decisions.includes(decision) ||
        (decision === "always" && !canSavePermission(view, item))
      )
        return;
      if (operationState(view.operationDecisions?.[capability], true, true) !== "enabled") return;
      const frozenCapabilityRevision = view.capabilityRevision ?? undefined;
      if (decidingRef.current.has(item.id)) return; // 同步单飞：连点只发一次
      decidingRef.current.add(item.id);
      const seq = (decisionSeqRef.current += 1);
      const myEpoch = decisionEpochRef.current;
      decisionSeqByItemRef.current[item.id] = seq;
      setDeciding((prev) => ({ ...prev, [item.id]: decision }));
      const actionId = newNativeActionId();
      // 恢复锚（G3）：派发前落锚（只含 id）；pending 行消失/页面刷新后仍可从这里核对
      if (
        !addActionAnchor(sessionId, { actionId, kind: "decide", targetId: item.id, windowIdentity })
      ) {
        decidingRef.current.delete(item.id);
        setDeciding((prev) => {
          const next = { ...prev };
          delete next[item.id];
          return next;
        });
        setDecisionNotes((prev) => ({
          ...prev,
          [item.id]: {
            kind: "rejected",
            text: i18n.t("mobile.openCodeNative.receipt.actionStorageUnavailable"),
          },
        }));
        return;
      }
      rememberActionBinding(actionId, view.bindingToken);
      const slot = "decide:" + item.id;
      trackFirstReceipt(slot, actionId);
      const currentDecision = () =>
        decisionSeqByItemRef.current[item.id] === seq || continuedReceipt(slot, actionId);
      const recordActionConnectivity = beginActionConnectivity();
      try {
        const action = await submitOpenCodeAction(
          {
            actionId,
            sessionId,
            bindingToken: view.bindingToken,
            operation: {
              kind: "decide",
              requestId: item.id,
              contextToken: item.context_token,
              decision,
            },
          },
          undefined,
          undefined,
          windowIdentity,
          frozenCapabilityRevision
        );
        if (!currentDecision()) {
          if (isConclusiveAction(action)) removeConcludedAnchor(sessionId, actionId);
          return;
        } // 迟到回执只收敛原动作锚
        recordActionConnectivity(action.connectivityStages);
        if (
          action.state === "unknown_confirmed" ||
          (action.state === "not_sent" && action.reasonCode === "unverifiable_generation")
        ) {
          removeConcludedAnchor(sessionId, actionId);
          setDecisionNotes((prev) => ({
            ...prev,
            [item.id]: {
              kind: "rejected",
              text: i18n.t("mobile.openCodeNative.receipt.closedUnknown"),
            },
          }));
          return;
        }
        if ((action.state === "not_sent" && action.reasonCode) || action.state === "not_accepted") {
          removeConcludedAnchor(sessionId, actionId); // 零写出：锚无意义
          setDecisionNotes((prev) => ({
            ...prev,
            [item.id]: {
              kind: "rejected",
              text: i18n.t("mobile.openCodeNative.pending.decisionNotSent"),
              // 受控码要留给用户看：否则「没有生效」无法与「网络抖动」区分（评审 M-7）
              code: action.reasonCode ?? null,
            },
          }));
          return;
        }
        if (isConclusiveAction(action)) {
          removeConcludedAnchor(sessionId, actionId); // 已定案：不再需要核对入口
          setDecisionNotes((prev) => ({
            ...prev,
            [item.id]: { kind: action.state === "settled" ? "settled" : "submitted", decision },
          }));
          // 权威结论仍看原生投影（pending 是否消失由服务端读回决定）
          refresh();
          return;
        }
        // acknowledged / dispatching / unconfirmed：结果未确认，只给只读核对（锚保留）
        setDecisionNotes((prev) => ({
          ...prev,
          [item.id]: {
            kind: "unknown",
            actionId,
            code: action.reasonCode ?? null,
            decision,
            accepted: action.state === "acknowledged",
          },
        }));
      } catch (e) {
        if (!currentDecision()) return;
        const err = e instanceof ApiError ? e : new ApiError(null, String(e));
        recordActionConnectivity(apiErrorConnectivityStages(err));
        const code = nativeErrorCode(err);
        if (err.status === 409 && code === "OC_REQUEST_SETTLED") {
          // 该审批已在原生侧定案：只呈现原生结果（重读投影），不重发、不归因
          removeConcludedAnchor(sessionId, actionId);
          setDecisionNotes((prev) => ({ ...prev, [item.id]: { kind: "settled" } }));
          refresh();
          return;
        }
        if (err.status !== null && isDefiniteRefusal(code)) {
          // 派发前受控拒绝（含 409 的 OC_ROUTE_CHANGED / OC_ACTION_CONFLICT）：确定零写出
          removeConcludedAnchor(sessionId, actionId);
          setDecisionNotes((prev) => ({
            ...prev,
            [item.id]: { kind: "rejected", text: errorCopy(err) },
          }));
          return;
        }
        // 其余（含传输类 409 / 网络层异常）：结果未确认，只给只读核对（锚保留）
        setDecisionNotes((prev) => ({
          ...prev,
          [item.id]: { kind: "unknown", actionId, code, decision },
        }));
        if (err.status === 409) refresh();
      } finally {
        if (decisionEpochRef.current === myEpoch && decisionSeqByItemRef.current[item.id] === seq) {
          decidingRef.current.delete(item.id);
          setDeciding((prev) => {
            const next = { ...prev };
            delete next[item.id];
            return next;
          });
        }
      }
    },
    [
      writeGateOpen,
      refresh,
      sessionId,
      view,
      trackFirstReceipt,
      continuedReceipt,
      removeConcludedAnchor,
      windowIdentity,
      beginActionConnectivity,
    ]
  );

  /** 审批未确认时的**只读核对**（不是重发）。与提交同款代际闸：换会话后迟到的核对
   *  结果不得写进已清空的回执表，也不得触发一次属于旧会话的 `refresh`。 */
  const handleDecisionVerify = useCallback(
    async (requestId: string, actionId: string) => {
      if (decisionVerifyingRef.current.has(requestId)) return;
      decisionVerifyingRef.current.add(requestId);
      const myEpoch = decisionEpochRef.current;
      setDecisionVerifying(requestId);
      try {
        const action = await verifyOpenCodeActionWithTimeout(actionId);
        if (concludedActionIds.current.has(actionId)) return;
        if (
          decisionEpochRef.current !== myEpoch &&
          !continuedReceipt("decide:" + requestId, actionId)
        ) {
          if (isConclusiveAction(action)) removeConcludedAnchor(sessionId, actionId);
          return;
        } // 迟到核对只收敛原动作锚
        if (
          action.state === "unknown_confirmed" ||
          (action.state === "not_sent" && action.reasonCode === "unverifiable_generation")
        ) {
          removeConcludedAnchor(sessionId, actionId);
          setDecisionNotes((prev) => {
            const note = prev[requestId];
            if (!note || note.kind !== "unknown" || note.actionId !== actionId) return prev;
            return {
              ...prev,
              [requestId]: {
                kind: "rejected",
                text: i18n.t("mobile.openCodeNative.receipt.closedUnknown"),
              },
            };
          });
          return;
        }
        if ((action.state === "not_sent" && action.reasonCode) || action.state === "not_accepted") {
          removeConcludedAnchor(sessionId, actionId);
          setDecisionNotes((prev) => {
            const note = prev[requestId];
            if (!note || note.kind !== "unknown" || note.actionId !== actionId) return prev;
            return {
              ...prev,
              [requestId]: {
                kind: "rejected",
                text: i18n.t("mobile.openCodeNative.pending.decisionNotSent"),
                code: action.reasonCode ?? null,
              },
            };
          });
          return;
        }
        if (isConclusiveAction(action)) {
          removeConcludedAnchor(sessionId, actionId);
          setDecisionNotes((prev) => {
            const note = prev[requestId];
            if (!note || note.kind !== "unknown" || note.actionId !== actionId) return prev;
            return {
              ...prev,
              [requestId]: {
                kind: action.state === "settled" ? "settled" : "submitted",
                decision: note.decision,
              },
            };
          });
          refresh();
          return;
        }
        // acknowledged / dispatching / unconfirmed：仍无法判定，保留锚与核对入口
        setDecisionNotes((prev) => {
          const note = prev[requestId];
          if (!note || note.kind !== "unknown" || note.actionId !== actionId) return prev;
          return {
            ...prev,
            [requestId]: {
              kind: "unknown",
              actionId,
              code: action.reasonCode ?? null,
              accepted: action.state === "acknowledged",
              decision: note.decision,
            },
          };
        });
      } catch {
        // 核对失败/超时/中止/404 都不是动作结论：锚与「未确认」保持，核对键恢复可点。
        // 404 只说明当前没查到（首次派发可能仍在 reserve 之前），绝不折成零写出。
      } finally {
        if (decisionEpochRef.current === myEpoch) {
          decisionVerifyingRef.current.delete(requestId);
          setDecisionVerifying((cur) => (cur === requestId ? null : cur));
        }
      }
    },
    [refresh, sessionId, removeConcludedAnchor, continuedReceipt]
  );

  // POST 和同号核对只触发正式读取，当前模式始终取独立名单中的 current。
  const refreshSettledMode = useCallback(
    (binding: string, target: string) => {
      setAgentNotice(null);
      setAgentPendingProof(null);
      agentFetchSeqRef.current += 1;
      pendingAgentSwitchReadRef.current = { binding, epoch: agentActionEpochRef.current, target };
      setAgentReadStale(true);
      refresh();
    },
    [refresh]
  );

  /** 「未确认动作」行的**只读核对**（不是重发）：结论落地才删锚；超时/中止/网络失败
   *  只是「这次没读到」——锚保留、行保留、按钮恢复可点，绝不折成 `not_sent`。
   *
   *  404 同样不是结论（锚龄也不构成证据）：首发可能仍在 reserve 之前、账本行还没建立。
   *  行保留、按钮恢复可点，只提示「尚未查到，结果仍未确认」。 */
  const handleAnchorVerify = useCallback(
    async (item: OpenCodeActionAnchor) => {
      const origin = originalWindowSource(item, windowIdentity);
      if (
        anchorVerifyingRef.current.has(item.actionId) ||
        (origin && originalBusyRef.current.has(item.actionId))
      )
        return;
      if (origin) updateOriginalBusy(item.actionId, "verify");
      autoVerifyDoneRef.current.add(item.actionId);
      anchorVerifyingRef.current.add(item.actionId);
      const mySessionEpoch = anchorSessionEpochRef.current;
      const myDecisionEpoch = decisionEpochRef.current;
      const myStopEpoch = stopActionEpochRef.current;
      const myBindingEpoch = sendBindingEpochRef.current;
      const listEpoch = actionListSuccessEpochRef.current;
      const originEpoch = retractEpochRef.current;
      const originalPairing = currentPairingEpoch();
      // 仅本页原号允许跨首次建行。旧动作仍只能按原有的首次绑定采纳规则核对。
      const continuesFirst = () => {
        if (!windowIdentity || item.windowIdentity !== windowIdentity) return false;
        if (item.kind === "set_agent")
          return (
            continuedReceipt("mode", item.actionId) &&
            firstReceipts.current.get("mode")?.modeTarget === item.targetId
          );
        if (item.kind === "decide")
          return continuedReceipt("decide:" + item.targetId, item.actionId);
        return (
          (item.kind === "stop" || item.kind === "send") &&
          item.targetId === sessionId &&
          continuedReceipt(item.kind, item.actionId)
        );
      };
      const bindingEpochStale = () => {
        if (
          origin &&
          (originEpoch !== retractEpochRef.current || originalPairing !== currentPairingEpoch())
        )
          return true;
        const adoption = firstBindingAdoptionRef.current;
        const current = sendBindingEpochRef.current;
        if (current === myBindingEpoch || (current === myBindingEpoch + 1 && continuesFirst()))
          return false;
        return !(
          adoption !== null &&
          adoption.sessionId === sessionId &&
          adoption.epoch === current &&
          adoption.epoch === myBindingEpoch + 1
        );
      };
      setAnchorVerifying(item.actionId);
      setAnchorChecks((prev) => {
        const next = { ...prev };
        delete next[item.actionId];
        return next;
      });
      // 新一次核对可重新显示（关闭提醒只是收起 UI，不锁死入口）。
      setDismissedAnchorChecks((prev) => {
        if (!prev.has(item.actionId)) return prev;
        const next = new Set(prev);
        next.delete(item.actionId);
        return next;
      });
      try {
        const action = await (origin
          ? verifyOriginalWindowAction(item.actionId)
          : verifyOpenCodeActionWithTimeout(item.actionId));
        if (concludedActionIds.current.has(item.actionId)) return;
        if (
          anchorSessionEpochRef.current === mySessionEpoch &&
          !bindingEpochStale() &&
          isUserAbandoned(action)
        ) {
          removeConcludedAnchor(sessionId, item.actionId);
          return;
        }
        if (anchorSessionEpochRef.current !== mySessionEpoch || bindingEpochStale()) return; // 迟到核对：不落地
        const continued = continuesFirst();
        if (isConclusiveAction(action)) {
          removeConcludedAnchor(sessionId, item.actionId, origin ? undefined : action);
          // 旧页面只解除本人原号，不能拿另一窗的结果修改本页审批、停止或模式。
          if (origin && item.kind !== "retract") return;
          setAnchorChecks((prev) => {
            const next = { ...prev };
            delete next[item.actionId];
            return next;
          });
          // 一次性反馈：本次核对已收敛（自动淡出，不常驻、不等于任何重发/账本改写）。
          const retractReceipt =
            item.kind === "retract" && action.state === "settled"
              ? action.reasonCode === "inbox_cancelled"
                ? i18n.t("mobile.openCodeNative.inbox.retracted")
                : action.reasonCode === "delivered_before_retract"
                  ? i18n.t("mobile.openCodeNative.inbox.consumed")
                  : null
              : null;
          setAnchorVerifyNotice({
            text:
              retractReceipt ?? i18n.t("mobile.openCodeNative.unresolvedActions.verifySucceeded"),
          });
          if (
            continued &&
            item.kind === "set_agent" &&
            action.state === "settled" &&
            (action.reasonCode === "agent_switched" || action.reasonCode === "agent_configured") &&
            readBindingRef.current
          ) {
            refreshSettledMode(readBindingRef.current, item.targetId);
          }
          if (item.kind === "retract") {
            // F5 后核对也只显示原动作的正式结论，绝不凭锚恢复取稿意图。
            refresh();
          }
          if (
            item.kind === "stop" &&
            (stopActionEpochRef.current === myStopEpoch || continued) &&
            stopReceiptActionRef.current === item.actionId
          ) {
            if (action.state === "settled") {
              setStopReceiptWithRev(
                {
                  kind: action.reasonCode === "already_idle" ? "idle" : "interrupted",
                },
                currentObjectRevRef.current
              );
            } else if (
              action.state === "unknown_confirmed" ||
              (action.state === "not_sent" && action.reasonCode === "unverifiable_generation")
            ) {
              setStopReceiptWithRev(
                {
                  kind: "error",
                  reason: i18n.t("mobile.openCodeNative.receipt.closedUnknown"),
                },
                currentObjectRevRef.current
              );
            } else if (
              (action.state === "not_sent" && action.reasonCode) ||
              action.state === "not_accepted"
            ) {
              setStopReceiptWithRev({ kind: "verifiedNotSent" }, currentObjectRevRef.current);
            }
          }
          if (
            item.kind === "decide" &&
            item.targetId &&
            (decisionEpochRef.current === myDecisionEpoch || continued)
          ) {
            const closedUnknown =
              action.state === "unknown_confirmed" ||
              (action.state === "not_sent" && action.reasonCode === "unverifiable_generation");
            const rejected = action.state === "not_sent" || action.state === "not_accepted";
            setDecisionNotes((prev) => {
              const note = prev[item.targetId!];
              if (!note || note.kind !== "unknown" || note.actionId !== item.actionId) return prev;
              return {
                ...prev,
                [item.targetId!]: closedUnknown
                  ? {
                      kind: "rejected",
                      text: i18n.t("mobile.openCodeNative.receipt.closedUnknown"),
                    }
                  : rejected
                    ? {
                        kind: "rejected",
                        text: i18n.t("mobile.openCodeNative.pending.decisionNotSent"),
                        code: action.reasonCode ?? null,
                      }
                    : {
                        kind: action.state === "settled" ? "settled" : "submitted",
                        decision: note.decision,
                      },
              };
            });
            if (!rejected) refresh();
          }
          if (item.kind === "send") {
            // 发送结论落地：刷新一次权威视图/队列，原生 inbox 里的对应项随之收敛
            refresh();
          }
        }
        // P3-1d：停止的受控未知（round_changed / readback_failed）不是失败——
        // 回执槽如实说明「已发出但原回合状态需核对」；只在仍属本次停止动作时落槽。
        if (
          item.kind === "stop" &&
          action.state === "unconfirmed" &&
          (stopActionEpochRef.current === myStopEpoch || continued) &&
          stopReceiptActionRef.current === item.actionId &&
          (action.reasonCode === "round_changed" || action.reasonCode === "readback_failed")
        ) {
          setStopReceiptWithRev(
            { kind: "unknown", reasonCode: action.reasonCode },
            currentObjectRevRef.current
          );
        }
        // 仍未确认：保留锚与行，允许再核对。
        // 本窗清单不包含无窗页的原窗阻挡锚，不能抹掉手动核对所得的派发状态。
        if (
          !isConclusiveAction(action) &&
          (origin || actionListSuccessEpochRef.current === listEpoch)
        ) {
          if (
            action.state === "unconfirmed" ||
            action.state === "dispatching" ||
            action.state === "not_sent" ||
            action.state === "acknowledged"
          ) {
            if (origin) {
              setOriginalWindowChecks((previous) => {
                const prior = previous.get(action.actionId);
                if (
                  prior?.windowIdentity === origin &&
                  prior.state === "dispatching" &&
                  action.state === "not_sent"
                )
                  return previous;
                return new Map(previous).set(action.actionId, {
                  windowIdentity: origin,
                  state: action.state,
                });
              });
            } else {
              const ledger = { state: action.state, nativeId: action.nativeId ?? undefined };
              setAnchorRows((prev) =>
                prev.sessionId === sessionId
                  ? {
                      ...prev,
                      rows: prev.rows.map((row) =>
                        row.actionId === action.actionId ? { ...row, ledger } : row
                      ),
                    }
                  : prev
              );
              const currentList = serverActionRowsRef.current;
              if (currentList.sessionId === sessionId) {
                currentList.rows = currentList.rows.map((row) =>
                  row.actionId === action.actionId
                    ? { ...row, ...ledger, runtimeDead: action.runtimeDead }
                    : row
                );
              }
            }
          }
          setAbandonAnchorError((cur) => (cur?.actionId === item.actionId ? null : cur));
          setDeadActionIds((prev) => {
            const next = new Set(prev);
            if (action.runtimeDead === true) next.add(action.actionId);
            else next.delete(action.actionId);
            return next;
          });
        }
        // 读到了、但仍未收敛：保留行，并显示一次原因（reasonCode 映射；未知码用通用句）。
        if (!isConclusiveAction(action)) {
          setAnchorChecks((prev) => ({
            ...prev,
            [item.actionId]: { kind: "unconfirmed", code: action.reasonCode ?? null },
          }));
          setDismissedAnchorChecks((prev) => {
            if (!prev.has(item.actionId)) return prev;
            const next = new Set(prev);
            next.delete(item.actionId);
            return next;
          });
        }
      } catch (e) {
        if (anchorSessionEpochRef.current !== mySessionEpoch || bindingEpochStale()) return;
        if (e instanceof ApiError && e.status === 404) {
          // 当前没查到 ≠ 零写出：锚与行都保留（老锚也一样），只提示稍后再核对
          setAnchorChecks((prev) => ({
            ...prev,
            [item.actionId]: { kind: "notFound", code: null },
          }));
          return;
        }
        // 15s 超时/中止/网络失败：只说明「没读到」，不是动作结论
        setAnchorChecks((prev) => ({
          ...prev,
          [item.actionId]: {
            kind: "failed",
            code: isAbortError(e)
              ? "OC_TRANSPORT_TIMEOUT"
              : e instanceof ApiError
                ? nativeErrorCode(e)
                : null,
          },
        }));
      } finally {
        if (anchorSessionEpochRef.current === mySessionEpoch) {
          if (origin) updateOriginalBusy(item.actionId);
          anchorVerifyingRef.current.delete(item.actionId);
          setAnchorVerifying((cur) => (cur === item.actionId ? null : cur));
        }
      }
    },
    [
      refresh,
      sessionId,
      removeConcludedAnchor,
      setStopReceiptWithRev,
      windowIdentity,
      continuedReceipt,
      refreshSettledMode,
      updateOriginalBusy,
    ]
  );

  /** patch3 D2：「确认终态未知并解锁重选」（H13 证据 §10-D2 的用户出口）。
   *
   *  文案如实（确认框）：该动作的结果最终未知，确认后本端不再等待，可重新选择目标；
   *  已有动作不会自动重发，账本保留「已确认未知」归档记录。
   *
   *  后端闸（fail-closed）：行代际仍可核对（当前活代际）→ 409 `OC_ACTION_STATE`
   *  零改写——前端把拒绝原因如实挂在行内短注，不解锁、不清锚。成功（`unknown_confirmed`
   *  归档态）才执行 `onConfirmed`（发送槽清锚解锁 / 锚行删除）。 */
  const confirmUnknownAllowed =
    view?.sessionId === sessionId
      ? view.readCapabilities?.confirmUnknown === true
      : error !== null && initialConfirmUnknown === true;
  const confirmUnknownAllowedRef = useRef(false);
  useLayoutEffect(() => {
    confirmUnknownAllowedRef.current = confirmUnknownAllowed;
  }, [confirmUnknownAllowed]);
  const confirmUnknownBusyRef = useRef(false);
  const [confirmUnknownBusy, setConfirmUnknownBusy] = useState<string | null>(null);
  /** 确认出口的拒绝/失败短注：**按 actionId 归行**（多个出口并存时只挂发起那次的那行，
   *  不在所有行上复读同一句——单处如实呈现）。 */
  const [confirmUnknownError, setConfirmUnknownError] = useState<{
    actionId: string;
    text: string;
  } | null>(null);
  const handleConfirmUnknown = useCallback(
    async (actionId: string, onConfirmed: (action: ActionView) => void) => {
      if (!confirmUnknownAllowedRef.current || confirmUnknownBusyRef.current) return;
      if (!window.confirm(i18n.t("mobile.openCodeNative.confirmUnknownHint"))) return;
      confirmUnknownBusyRef.current = true;
      setConfirmUnknownBusy(actionId);
      setConfirmUnknownError(null);
      const mySessionEpoch = anchorSessionEpochRef.current;
      const bindingEpoch = sendBindingEpochRef.current;
      try {
        const action = await confirmOpenCodeActionUnknown(actionId);
        if (
          anchorSessionEpochRef.current !== mySessionEpoch ||
          sendBindingEpochRef.current !== bindingEpoch
        )
          return; // 迟到回执：不落地
        if (action.state === "unknown_confirmed" || action.state === "confirmed")
          onConfirmed(action);
        else
          setConfirmUnknownError({
            actionId,
            text: i18n.t("mobile.openCodeNative.unresolvedActions.confirmUnknownRefused"),
          });
      } catch (e) {
        if (
          anchorSessionEpochRef.current !== mySessionEpoch ||
          sendBindingEpochRef.current !== bindingEpoch
        )
          return;
        setConfirmUnknownError({
          actionId,
          text:
            e instanceof ApiError ? errorCopy(e) : i18n.t("mobile.openCodeNative.errors.generic"),
        });
      } finally {
        confirmUnknownBusyRef.current = false;
        setConfirmUnknownBusy(null);
      }
    },
    []
  );

  /** 发送槽的确认出口：清发送锚 → 解锁发送 + 重选屏障解除；回执槽转「已确认未知」短注。 */
  const handleConfirmUnknownSend = useCallback(
    (actionId: string | null) => {
      if (actionId === null) return;
      const sendEpoch = sendEpochRef.current;
      void handleConfirmUnknown(actionId, (action) => {
        const storedAnchor = readAnchor(sessionId, windowIdentity);
        if (
          sendEpochRef.current !== sendEpoch ||
          (storedAnchor !== actionId && (storedAnchor !== null || anchor !== actionId))
        )
          return;
        // 作废此前在途的发送回执和核对，避免归档后重新建立旧锚。
        sendEpochRef.current += 1;
        sendingRef.current = false;
        setSending(false);
        settle(actionId, action, null);
        setVerifyFailed(false);
        setVerifyMissing(false);
        setVerifyErrorCode(null);
        refresh();
      });
    },
    [anchor, handleConfirmUnknown, refresh, sessionId, settle, windowIdentity]
  );

  /** 「未确认动作」行的放弃核对出口：先调用后端 abandon_unconfirmed，仅在明确收敛或 404 孤儿锚时清锚。 */
  const handleAbandonAnchorRow = useCallback(
    async (item: OpenCodeActionAnchor) => {
      const origin = originalWindowSource(item, windowIdentity);
      if (
        abandonAnchorBusy === item.actionId ||
        (origin && originalBusyRef.current.has(item.actionId))
      )
        return;
      if (origin) updateOriginalBusy(item.actionId, "abandon");
      const originEpoch = retractEpochRef.current;
      const originalPairing = currentPairingEpoch();
      const mySessionEpoch = anchorSessionEpochRef.current;
      const bindingEpoch = sendBindingEpochRef.current;
      const stale = () =>
        (origin &&
          (originEpoch !== retractEpochRef.current || originalPairing !== currentPairingEpoch())) ||
        anchorSessionEpochRef.current !== mySessionEpoch ||
        sendBindingEpochRef.current !== bindingEpoch ||
        concludedActionIds.current.has(item.actionId);
      setAbandonAnchorBusy(item.actionId);
      setAbandonAnchorError((cur) => (cur?.actionId === item.actionId ? null : cur));
      const clearLocalAnchor = () => {
        removeConcludedAnchor(sessionId, item.actionId);
        setAnchorChecks((prev) => {
          const next = { ...prev };
          delete next[item.actionId];
          return next;
        });
        setAbandonAnchorError((cur) => (cur?.actionId === item.actionId ? null : cur));
        if (origin && item.kind !== "retract") return;
        if (item.kind === "set_agent") {
          setAgentError(false);
          setAgentPendingProof(null);
        }
        if (
          item.kind === "stop" &&
          (stopReceiptActionRef.current === item.actionId || stopReceiptActionRef.current === null)
        ) {
          clearStopReceipt();
        }
        refresh();
      };
      try {
        const result = await abandonUnconfirmedOpenCodeAction(item.actionId);
        if (stale()) return;
        const converged = isConclusiveAction(result) || isUserAbandoned(result);
        if (converged) {
          clearLocalAnchor();
        } else {
          // 放弃可能先于首次核对返回派发证据。该原号只能继续核对。
          if (origin && result.state === "dispatching") {
            setOriginalWindowChecks((previous) =>
              new Map(previous).set(item.actionId, { windowIdentity: origin, state: result.state })
            );
            return;
          }
          setAbandonAnchorError({
            actionId: item.actionId,
            text: i18n.t("mobile.openCodeNative.unresolvedActions.abandonFailed"),
          });
        }
      } catch (e) {
        if (stale()) return;
        if (
          e instanceof ApiError &&
          e.status === 404 &&
          nativeErrorCode(e) === "OC_ACTION_NOT_FOUND"
        ) {
          clearLocalAnchor();
          return;
        }
        setAbandonAnchorError({
          actionId: item.actionId,
          text: i18n.t("mobile.openCodeNative.unresolvedActions.abandonFailed"),
        });
      } finally {
        if (anchorSessionEpochRef.current === mySessionEpoch) {
          if (origin) updateOriginalBusy(item.actionId);
          setAbandonAnchorBusy((cur) => (cur === item.actionId ? null : cur));
        }
      }
    },
    [
      abandonAnchorBusy,
      clearStopReceipt,
      refresh,
      removeConcludedAnchor,
      sessionId,
      windowIdentity,
      updateOriginalBusy,
    ]
  );

  /** 「未确认动作」行的确认出口：删锚行（账本保留归档态；若有队列可见面则如实归档）。 */
  const handleConfirmUnknownRow = useCallback(
    (item: OpenCodeActionAnchor) => {
      const origin = originalWindowSource(item, windowIdentity);
      const epoch = retractEpochRef.current;
      const pairing = currentPairingEpoch();
      void handleConfirmUnknown(item.actionId, () => {
        if (
          origin &&
          (epoch !== retractEpochRef.current ||
            pairing !== currentPairingEpoch() ||
            concludedActionIds.current.has(item.actionId))
        )
          return;
        removeConcludedAnchor(sessionId, item.actionId);
        setAnchorChecks((prev) => {
          const next = { ...prev };
          delete next[item.actionId];
          return next;
        });
        if (!origin || item.kind === "retract") refresh();
      });
    },
    [handleConfirmUnknown, refresh, sessionId, removeConcludedAnchor, windowIdentity]
  );

  const anchorCheckCopy = (note: (typeof anchorChecks)[string]) =>
    note.kind === "failed"
      ? i18n.t("mobile.openCodeNative.unresolvedActions.checkFailed")
      : note.kind === "notFound"
        ? i18n.t("mobile.openCodeNative.unresolvedActions.notFound")
        : anchorVerifyReasonCopy(note.code);
  const renderUnknownConfirmation = (item: OpenCodeRecoveryRow) => (
    <>
      {/* patch3 D2：确认终态未知并解锁重选（死代际行的用户出口；后端 fail-closed）。
                    在场判据 = 账本明确宣告 `runtimeDead === true`（未判定/活代际不提前出现）。 */}
      {!(originalWindowSource(item, windowIdentity) && item.ledger?.state === "dispatching") &&
        confirmUnknownAllowed &&
        deadActionIds.has(item.actionId) && (
          <button
            type="button"
            data-testid="native-action-confirm-unknown"
            data-action-id={item.actionId}
            disabled={confirmUnknownBusy !== null || originalBusy.has(item.actionId)}
            onClick={() => handleConfirmUnknownRow(item)}
            className={`${SMALL_BUTTON} ml-2`}
          >
            {confirmUnknownBusy === item.actionId
              ? i18n.t("mobile.openCodeNative.confirmUnknownBusy")
              : i18n.t("mobile.openCodeNative.confirmUnknown")}
          </button>
        )}
      {confirmUnknownError?.actionId === item.actionId && (
        <p data-testid="native-action-confirm-unknown-error" role="status" className="mt-0.5">
          {confirmUnknownError.text}
        </p>
      )}
    </>
  );

  /** 交回旧路径（显式、幂等；有未决动作时后端拒绝并零变更）。
   *
   *  **两步确认**（评审 Blocker 2）：后端在 409 里带回 `unverifiableActions`（换代前、
   *  再也无法核对的动作条数）。> 0 时**不自动强推**，先展示「作废 + 可能重复发送」
   *  的确认块；用户点确认后才带 `force: true` 再发一次。 */
  const handleReturnLegacy = useCallback(
    async (force = false) => {
      const actionBinding = readBindingRef.current;
      const routeVersion = view?.routeVersion;
      if (!allowLegacy || returningRef.current) return;
      if (
        !actionBinding ||
        typeof routeVersion !== "number" ||
        !Number.isSafeInteger(routeVersion) ||
        routeVersion < 1 ||
        (force &&
          (forceBindingRef.current !== actionBinding ||
            forceVersionRef.current !== routeVersion ||
            !forceActionIdsRef.current))
      ) {
        setReturnError(i18n.t("mobile.openCodeNative.reselectFailed"));
        return;
      }
      const epoch = sendBindingEpochRef.current;
      returningRef.current = true;
      setReturning(true);
      setReturnError(null);
      try {
        const result = await returnOpenCodeRouteToLegacy(
          sessionId,
          actionBinding,
          routeVersion,
          force,
          force ? (forceActionIdsRef.current ?? undefined) : undefined
        );
        if (sessionIdRef.current !== sessionId || sendBindingEpochRef.current !== epoch) return;
        onRouteChanged?.({
          abandoned: result.abandoned,
          bindingToken: result.bindingToken,
          routeVersion: result.routeVersion,
        });
      } catch (e) {
        if (sessionIdRef.current !== sessionId || sendBindingEpochRef.current !== epoch) return;
        const err = e instanceof ApiError ? e : new ApiError(null, String(e));
        const unverifiable = unverifiableActionsOf(err);
        const ids = err.data?.unverifiableActionIds;
        const offerVersion = err.data?.routeVersion;
        if (
          !force &&
          err.data?.forceAvailable === true &&
          unverifiable > 0 &&
          offerVersion === routeVersion &&
          Array.isArray(ids) &&
          ids.length === unverifiable &&
          ids.every((id) => typeof id === "string" && id.length > 0) &&
          new Set(ids).size === ids.length
        ) {
          // 确认仅覆盖服务端本次展示的精确候选集。
          forceBindingRef.current = actionBinding;
          forceVersionRef.current = routeVersion;
          forceActionIdsRef.current = ids as string[];
          setForceOffer(unverifiable);
        } else {
          setReturnError(
            err.data?.reasonCode === OC_RESPONSE_INVALID_MARKER
              ? i18n.t("mobile.openCodeNative.route.returnUnconfirmed")
              : errorCopy(err)
          );
        }
      } finally {
        if (sessionIdRef.current === sessionId && sendBindingEpochRef.current === epoch) {
          returningRef.current = false;
          setReturning(false);
        }
      }
    },
    [allowLegacy, onRouteChanged, sessionId, view?.routeVersion]
  );

  /** 选文件即上传（原生路径同样走既有受控落盘端点，拿到绝对路径后随新端点提交——
   *  `file://` URI 由后端按 action 目标拼装，手机只给受控目录内的绝对路径）。
   *
   *  单文件预算在**上传前**预检：超过 5 MiB 的文件不上传（上传端点自身仍是 20 MiB，
   *  但原生通道的保守预算是 5 MiB——让文件先落盘成功、再在原生写时失败是更差的体验）。
   *
   *  入口可用态 = 公共写门 ∧ Send 操作能力（H）：Send 不准入时后端随后必拒，
   *  不能先放上传、再让服务端拒绝（前后端脱节）。 */
  const addFiles = useCallback(
    (files: File[]) => {
      if (!attachmentEntryAllowed || !readBinding) return;
      for (const file of files) {
        const id = `${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
        if (file.size > NATIVE_ATTACHMENT_MAX_BYTES) {
          setAttachments((prev) => [
            ...prev,
            { id, name: file.name, status: "failed", errorCode: "too_large" },
          ]);
          continue;
        }
        const total = [...attachmentBudget.current.values()].reduce((sum, size) => sum + size, 0);
        if (attachmentBudget.current.size >= 10 || total + file.size > 20 * 1024 * 1024) {
          setAttachments((prev) => [
            ...prev,
            { id, name: file.name, status: "failed", errorCode: "message_limit" },
          ]);
          continue;
        }
        attachmentBudget.current.set(id, file.size);
        const controller = new AbortController();
        const epoch = attachmentEpoch.current;
        attachmentControllers.current.set(id, controller);
        setAttachments((prev) => [...prev, { id, name: file.name, status: "uploading" }]);
        void uploadAttachment(sessionId, file, {
          signal: controller.signal,
          identity: { expectedHostId: frozenHostId, agentType: "opencode" },
          context: {
            route: "opencode_native",
            bindingToken: readBinding,
            // 逐窗上下文：只透传本面板已有的窗口身份，不新造身份来源（undefined → 旧形态）
            windowIdentity,
            capabilityRevision: view?.capabilityRevision ?? undefined,
          },
        })
          .then((res) => {
            if (epoch !== attachmentEpoch.current || controller.signal.aborted) return;
            // 原生路由优先以 objectId 提交（后端按对象校验并原子消费）；旧主机/空对象
            // 回执回退 path。两者都空 = 上传没拿到可提交的引用，按失败处理（禁用发送）。
            const objectId =
              typeof res?.objectId === "string" && res.objectId.trim() ? res.objectId : undefined;
            const path = typeof res?.path === "string" && res.path.trim() ? res.path : undefined;
            // G1：逐窗上传（windowIdentity 存在）必须拿到非空 objectId 才可发送——后端
            // 按对象校验并原子消费，只回 path 的逐窗回执会在 Windows 侧被拒；仅非逐窗
            // 旧契约允许 path 回退。不满足即按失败处理（禁用发送，不塞进对象引用字段）。
            const ready = windowIdentity ? Boolean(objectId) : Boolean(objectId || path);
            setAttachments((prev) =>
              prev.map((a) =>
                a.id === id
                  ? ready
                    ? {
                        ...a,
                        status: "ready",
                        ...(objectId ? { objectId } : {}),
                        ...(path ? { path } : {}),
                        excludeWarning: res?.excludeWarning,
                      }
                    : { ...a, status: "failed", errorCode: "upload_rejected" }
                  : a
              )
            );
          })
          .catch((e: unknown) => {
            if (epoch !== attachmentEpoch.current || controller.signal.aborted) return;
            const failure = attachmentFailure(e);
            setAttachments((prev) =>
              prev.map((a) =>
                a.id === id
                  ? {
                      ...a,
                      status: "failed",
                      errorCode: failure.code,
                      refusalCode: failure.refusalCode,
                    }
                  : a
              )
            );
          })
          .finally(() => {
            if (attachmentControllers.current.get(id) === controller)
              attachmentControllers.current.delete(id);
          });
      }
    },
    [
      sessionId,
      attachmentEntryAllowed,
      readBinding,
      windowIdentity,
      frozenHostId,
      view?.capabilityRevision,
    ]
  );

  const { renderBody } = useMessageRenderers({
    // 无同源清单或原绑定已失效时保留只读正文。
    readOnly: windowIdentity !== undefined,
    openFile: NOOP_OPEN_FILE,
    files: NO_FILES,
  });

  const receiptNode = (() => {
    if (receipt === null) return null;
    switch (receipt.kind) {
      case "queued":
        return (
          <p data-testid="native-receipt-queued" className={RECEIPT_NEUTRAL}>
            {i18n.t("mobile.openCodeNative.receipt.queued")}
          </p>
        );
      case "acknowledged":
        // 2026-11-22 用户裁决：已受理属**正常流转**，不显示常驻回执
        // （「OpenCode 已受理，等待处理。」这条不要）。消息进正式记录后由正文呈现；
        // 需要用户处理的状态才留提示（失败 / 未知 / 未发出）。
        return null;
      case "confirmed":
        // 2026-12-08 用户口径：发送已确认/已定案属**正常流转**，不显示常驻绿色回执
        // （消息进正式记录后由正文呈现）。只有失败/被拒/未确认才保留提示。
        return null;
      case "settled":
        return null;
      case "notSent":
        return (
          <p data-testid="native-receipt-not-sent" className={RECEIPT_NEUTRAL}>
            {i18n.t("mobile.openCodeNative.receipt.notSent")}
            {reasonSuffix(receipt.code)}
          </p>
        );
      case "notAccepted":
        return (
          <p data-testid="native-receipt-not-accepted" className={RECEIPT_NEUTRAL}>
            {i18n.t("mobile.openCodeNative.receipt.notAccepted")}
            {reasonSuffix(receipt.code)}
          </p>
        );
      case "abandoned":
        return (
          <p data-testid="native-receipt-abandoned" className={RECEIPT_NEUTRAL}>
            {i18n.t("mobile.openCodeNative.receipt.abandoned")}
          </p>
        );
      case "unknownClosed":
        return (
          <p data-testid="native-receipt-unknown-closed" className={RECEIPT_NEUTRAL}>
            {i18n.t("mobile.openCodeNative.receipt.closedUnknown")}
          </p>
        );
      case "unknownConfirmed":
        return (
          <p data-testid="native-receipt-unknown-confirmed" className={RECEIPT_NEUTRAL}>
            {i18n.t("mobile.openCodeNative.receipt.unknownConfirmed")}
          </p>
        );
      case "rejected":
        return (
          <p data-testid="native-receipt-rejected" className={RECEIPT_ERR}>
            {receipt.text}
          </p>
        );
      default:
        return null;
    }
  })();

  // ===== 未收敛块（唯一出口块；可见性只由锚决定，R-1）=====
  // 回执只决定**措辞**与 testid，不决定是否出现。标题永远只描述「结果仍未确认」这一事实
  // ——**绝不复用发送语义的错误句**（「本次未写出」是另一个结论，R-1②）；核对失败的
  // 技术原因只作为**附注**出现，且用中性的原因词，不携带任何写没写出的断言。
  const unresolvedActionId = receipt?.kind === "unknown" ? receipt.actionId : anchor;
  const unresolvedTitle = i18n.t(
    verifyMissing
      ? "mobile.openCodeNative.receipt.verifyNotFound"
      : verifyFailed
        ? "mobile.openCodeNative.receipt.unresolvedVerifyFailed"
        : receipt?.kind === "unknown"
          ? "mobile.openCodeNative.receipt.unconfirmed"
          : "mobile.openCodeNative.receipt.recovery"
  );
  /** 核对失败的原因词（中性）：受控码只作为附注展示，不参与任何结论。
   *  404 没有「原因词」可言——它只说明当前没查到，标题已经说清。 */
  const unresolvedDetail = verifyMissing
    ? null
    : verifyFailed
      ? i18n.t("mobile.openCodeNative.receipt.verifyFailedDetail", {
          detail: verifyCauseCopy(verifyErrorCode),
        })
      : receipt?.kind === "unknown" && receipt.code
        ? i18n.t("mobile.openCodeNative.receipt.unknownCode", { code: receipt.code })
        : null;
  const unresolvedTestId = verifyMissing
    ? "native-verify-not-found"
    : verifyFailed
      ? "native-verify-failed"
      : receipt?.kind === "unknown"
        ? "native-receipt-unconfirmed"
        : receipt === null
          ? "native-recovery"
          : "native-verify-failed";
  const unresolvedVerifyTestId = receipt === null ? "native-recovery-verify" : "native-verify";
  // 原窗手动核对结果只装饰当前阻挡行，不写入本窗清单。
  const withOriginalCheck = (item: OpenCodeRecoveryRow | undefined) => {
    if (!item || !originalWindowSource(item, windowIdentity)) return item;
    const checked = originalWindowChecks.get(item.actionId);
    return checked && checked.windowIdentity === item.windowIdentity
      ? { ...item, ledger: { state: checked.state } }
      : item;
  };
  const blockedModeAnchor = withOriginalCheck(
    actionAnchors.find((row) => row.operation === "set_agent") ??
      (view
        ? findUnresolvedAction(sessionId, "set_agent", sessionId, view.bindingToken, windowIdentity)
        : undefined)
  );
  const modeLocked = !!blockedModeAnchor;
  const legacySendAnchor = windowIdentity ? readAnchor(sessionId) : null;
  /** 本地 send 锚仅为已证受理而写入。有正式账本时，以最新的状态与原生 ID 为准。 */
  const isAcknowledgedSend = (item: OpenCodeRecoveryRow) =>
    item.kind === "send" &&
    item.actionId !== legacySendAnchor &&
    (!item.ledger || (item.ledger.state === "acknowledged" && !!item.ledger.nativeId?.trim()));
  /** R3-slim：已证受理属正常流转，**不再单独成列表**（正文里那条消息就是它的呈现）。
   *  但死代际的已受理动作仍需可执行出口（只读核对 / 确认终态未知），因此只把它们并入
   *  「未确认动作」区。活代际若前序阻断或已从收件箱消失，也须保留本人恢复入口。 */
  const acknowledgedSends = actionAnchors.filter(isAcknowledgedSend);
  /** 当前锁着输入区的那个发送锚（`unresolvedActionId`）。
   *
   *  它已经有唯一的出口块（`native-receipt-unconfirmed` / `native-recovery` 那一块，
   *  带核对与放弃），因此同一 action ID 的清单行**不再重复成行**——否则同屏出现两个
   *  核对按钮，而清单行那一个核对成功也不会解除发送锁（它走的是另一条收敛路径）。
   *  清单行只在「锚已不在」或「死代际」时补充呈现。 */
  const lockedSendActionId = unresolvedActionId;
  /** 在途（`dispatching` / `queued`）**不进「未确认动作」区**：它只是还没回来，
   *  不是需要用户处理的事实。让它出现在这里会让人以为切换失败（2026-11-22 现场）。
   *  模式切换在途的说明由模式行自己就地呈现（`native-action-inflight`）。
   *  注意：`set_agent` 在途只是暂不列；一旦转成 `unconfirmed`，它会立刻回到本列表
   *  （仍然可核对、仍然不重发）。 */
  const isInFlightRow = (item: OpenCodeRecoveryRow) =>
    item.ledger?.state === "dispatching" || item.ledger?.state === "queued";
  /** 仅有可打开的模式弹窗且当前行可以在里面核对时，才收起在飞的模式项。
   *  send 的 `dispatching` 仍必须可见：那是「已取得派发权、结果待核对」，
   *  核对入口不能因为它是中间态而消失。 */
  const isHiddenInFlight = (item: OpenCodeRecoveryRow) =>
    item.kind === "set_agent" &&
    item.actionId === blockedModeAnchor?.actionId &&
    isInFlightRow(item) &&
    agentViewApplicable &&
    !!agentView?.options.length;
  /** D25：活代际的 `acknowledged` 行一旦已从当前可读的 `view.inbox` 消失，就不得再隐藏，
   *  否则会在账本侧静默阻断后续发送而用户无核对/放弃出口。`view === null` 或
   *  `view.inboxUnavailable` 时不推断消息消失。前序缺证单独保留原动作核对和本端放弃。 */
  const isAcknowledgedAbsentFromLiveInbox = (item: OpenCodeRecoveryRow) => {
    const nativeId = item.ledger?.nativeId?.trim();
    if (!isAcknowledgedSend(item) || !nativeId) return false;
    return (
      view !== null && !view.inboxUnavailable && !view.inbox.some((entry) => entry.id === nativeId)
    );
  };
  // 无窗旧入口保守匹配已知窗锚，却不能搬入另一窗的普通清单。仅补真正阻挡的本地原 ID，
  // 由用户主动核对或放弃；没有身份的历史锚继续按原有来源单列。
  const stopBlocker =
    view?.runtimeState === "running"
      ? findUnresolvedAction(sessionId, "stop", sessionId, view.bindingToken, windowIdentity)
      : undefined;
  const pendingBlockers = new Map(
    pendingRows.map((p) => [
      p,
      view
        ? findUnresolvedAction(
            sessionId,
            p.kind === "form" ? "answer" : "decide",
            p.id,
            view.bindingToken,
            windowIdentity
          )
        : undefined,
    ])
  );
  const originalWindowBlockers: OpenCodeRecoveryRow[] = [];
  if (!windowIdentity && view?.sessionId === sessionId) {
    const blockers = [
      stopBlocker,
      ...pendingBlockers.values(),
      ...view.inbox.map(localRetractAnchor),
    ];
    // 有名单时模式弹窗是唯一出口，名单缺失时仍保留原号手动处置。
    if (!agentViewApplicable || !agentView?.options.length) blockers.push(blockedModeAnchor);
    for (const blocker of blockers) {
      const row = withOriginalCheck(blocker);
      if (
        row?.windowIdentity &&
        !originalWindowBlockers.some((other) => other.actionId === row.actionId)
      )
        originalWindowBlockers.push(row);
    }
  }
  const unresolvedAnchorRows = actionAnchors.concat(originalWindowBlockers).filter((item) => {
    if (item.actionId === lockedSendActionId || item.actionId === activeControl) return false;
    // 本地队列项（`queued`）仅在 `OpenCodeNativeQueue` 呈现，避免重复出现在「未确认动作」。
    if (item.ledger?.state === "queued") return false;
    if (isHiddenInFlight(item)) return false;
    return (
      !isAcknowledgedSend(item) ||
      view?.previousDispatchReason === "previous_dispatch_unverified" ||
      isAcknowledgedAbsentFromLiveInbox(item) ||
      deadActionIds.has(item.actionId) ||
      (!!item.windowIdentity && !readActionListAllowed)
    );
  });
  // 只关联用户点开的原项与同窗清单已存在的无锚行。位次只供显示，不参与 ID 对应。
  const listedRetracts = unresolvedAnchorRows.filter(
    (row) => !row.targetId && row.operation === "retract"
  );
  const represented = [
    lockedSendActionId,
    activeControl,
    ...unresolvedAnchorRows.map((row) => row.actionId),
  ];
  const visibleIds = listedRetracts.map((row) => row.actionId);
  const reviewScope = JSON.stringify([
    inboxScope,
    runtimeIdentityKey,
    frozenHostId,
    view?.revision,
    confirmUnknownAllowed,
    windowDetached,
    staleWindowRead,
    inboxViewStale,
    readFailed,
    bindingRefused,
    readActionListAllowed,
    view?.readCapabilities?.verifyAction,
    view?.inboxUnavailable,
    retiredInboxScope,
    view?.inbox.map((item) => [item.id, item.objectRevision, item.retractBlock]),
    listedRetracts.map((row) => [
      row.actionId,
      row.ledger?.state,
      row.ledger?.nativeId,
      deadActionIds.has(row.actionId),
    ]),
  ]);
  type LocatedRetract = { itemId: string; action: ActionView; selection: number; focus: boolean };
  const reviewOwner = JSON.stringify([sessionId, windowIdentity, frozenHostId, viewPairingEpoch]);
  const [locatedRetracts, setLocatedRetracts] = useState<{
    owner: string;
    scope: string;
    rows: Map<string, LocatedRetract | null>;
  } | null>(null);
  // 同项原号分散在普通清单和条目旁。只按本次精确找回的完整集合判断是否还有等待。
  const pendingRetracts = useRef(new Map<string, Set<string>>());
  useLayoutEffect(() => {
    pendingRetracts.current.clear();
  }, [reviewScope]);
  const locateSequence = useRef(0);
  const latestLocateItem = useRef<string | null>(null);
  // 位置过期只清对应关系。原号仍须先核对，不能恢复普通列表的直接放弃。
  const protectedRows = locatedRetracts?.owner === reviewOwner ? locatedRetracts.rows : null;
  const located = locatedRetracts?.scope === reviewScope ? protectedRows : null;
  useLayoutEffect(() => {
    if (!locatedRetracts || located) return;
    setLocatedRetracts(
      protectedRows
        ? {
            owner: reviewOwner,
            scope: reviewScope,
            rows: new Map([...protectedRows.keys()].map((id) => [id, null])),
          }
        : null
    );
  }, [located, locatedRetracts, protectedRows, reviewOwner, reviewScope]);
  const protectedReview = (actionId: string) => {
    if (!protectedRows?.has(actionId) || !visibleIds.includes(actionId)) return null;
    if (
      viewPairingEpoch !== pairingEpoch ||
      (error instanceof ApiError && (error.status === 401 || error.status === 403)) ||
      !readActionListAllowed ||
      view?.readCapabilities?.verifyAction !== true ||
      currentConfirmedHostId() !== frozenHostId
    )
      return <p>{i18n.t("mobile.openCodeNative.inbox.reviewUnavailable")}</p>;
    return (
      <OpenCodeInboxReview
        key={JSON.stringify([reviewScope, actionId])}
        originalId={actionId}
        hostId={frozenHostId}
        pairingEpoch={pairingEpoch}
        confirmAllowed={confirmUnknownAllowed}
        refresh={refresh}
        onConcluded={(action) => dismissConcludedRow(sessionId, action.actionId)}
      />
    );
  };
  const reviewInboxRetract = (item: InboxView, listed?: LocatedRetract) => {
    if (
      item.retractBlock !== "own_pending" ||
      !view ||
      localRetractAnchor(item) ||
      unresolvedAnchorRows.some(
        (row) => row.operation === "retract" && row.ledger?.nativeId === item.id
      )
    )
      return null;
    if (
      !windowIdentity?.trim() ||
      !readBinding?.trim() ||
      typeof item.objectRevision !== "string" ||
      !item.objectRevision.trim() ||
      !readActionListAllowed ||
      view.readCapabilities?.verifyAction !== true ||
      inboxViewStale ||
      retiredInboxScope === inboxScope ||
      readFailed ||
      bindingRefused ||
      view.inboxUnavailable ||
      !nonBlankInboxField(item.id) ||
      !nonBlankInboxField(view.capabilityRevision) ||
      currentConfirmedHostId() !== frozenHostId
    )
      return (
        <p className="text-[var(--mut)]">
          {i18n.t("mobile.openCodeNative.inbox.reviewUnavailable")}
        </p>
      );
    return (
      <OpenCodeInboxReview
        key={JSON.stringify([reviewScope, item.id, listed?.selection])}
        position={view.inbox.indexOf(item) + 1}
        listed={listed?.action}
        focusListed={listed?.focus}
        onLocate={(matches, pending) => {
          if (pending)
            pendingRetracts.current.set(item.id, new Set(pending.map((action) => action.actionId)));
          else pendingRetracts.current.delete(item.id);
          for (const action of pending ?? []) retireAbandonedNotice(item.id, action.actionId);
          if (matches === null) latestLocateItem.current = item.id;
          const focus = latestLocateItem.current === item.id;
          const selection = ++locateSequence.current;
          setLocatedRetracts((previous) => {
            const rows = new Map(previous?.owner === reviewOwner ? previous.rows : []);
            for (const [id, old] of rows) if (old?.itemId === item.id) rows.set(id, null);
            for (const action of matches ?? [])
              rows.set(action.actionId, {
                itemId: item.id,
                action,
                selection,
                focus: focus && action === matches?.[0],
              });
            return rows.size ? { owner: reviewOwner, scope: reviewScope, rows } : null;
          });
        }}
        onConcluded={(action) => {
          if (visibleIds.includes(action.actionId)) dismissConcludedRow(sessionId, action.actionId);
          const remaining = pendingRetracts.current.get(item.id);
          remaining?.delete(action.actionId);
          if (isUserAbandoned(action) && remaining?.size === 0 && !localRetractAnchor(item))
            setRetractNotes((prev) => ({
              ...prev,
              [item.id]: {
                actionId: action.actionId,
                revision: item.objectRevision,
                kind: "reviewAbandoned",
              },
            }));
        }}
        sessionId={sessionId}
        windowIdentity={windowIdentity}
        binding={readBinding}
        itemId={item.id}
        revision={item.objectRevision}
        hostId={frozenHostId}
        pairingEpoch={pairingEpoch}
        confirmAllowed={confirmUnknownAllowed}
        visibleIds={visibleIds}
        refresh={refresh}
      />
    );
  };
  /** 关闭只影响提示和待触发的自动核对，未决锁、手动核对与放弃入口始终同在。 */
  const autoVerifyAnchorRows = unresolvedAnchorRows.filter(
    (item) =>
      !(protectedRows?.has(item.actionId) && visibleIds.includes(item.actionId)) &&
      !dismissedAnchorChecks.has(item.actionId) &&
      (!item.windowIdentity || item.windowIdentity === windowIdentity)
  );
  const visibleUnresolvedIdsRef = useRef<Set<string>>(new Set());
  useEffect(() => {
    visibleUnresolvedIdsRef.current = new Set(autoVerifyAnchorRows.map((item) => item.actionId));
  }, [autoVerifyAnchorRows]);
  /** 未确认行动作出现 15s 后自动做一次**只读核对**（不重发）；
   *  手动核对、关闭提醒、已收敛都会阻止重复触发。 */
  useEffect(() => {
    const timers = autoVerifyTimersRef.current;
    const visibleIds = new Set(autoVerifyAnchorRows.map((item) => item.actionId));
    for (const [actionId, entry] of timers) {
      if (!visibleIds.has(actionId)) {
        entry.clear(entry.handle);
        timers.delete(actionId);
      }
    }
    for (const item of autoVerifyAnchorRows) {
      if (autoVerifyDoneRef.current.has(item.actionId)) continue;
      if (timers.has(item.actionId)) continue;
      const handle = window.setTimeout(() => {
        timers.delete(item.actionId);
        if (!visibleUnresolvedIdsRef.current.has(item.actionId)) return;
        if (anchorVerifyingRef.current.has(item.actionId)) return;
        if (autoVerifyDoneRef.current.has(item.actionId)) return;
        autoVerifyDoneRef.current.add(item.actionId);
        void handleAnchorVerify(item);
      }, autoVerifyDelayMs);
      timers.set(item.actionId, {
        handle,
        clear: window.clearTimeout.bind(window),
      });
    }
  }, [autoVerifyAnchorRows, autoVerifyDelayMs, handleAnchorVerify]);
  useEffect(
    () => () => {
      for (const entry of autoVerifyTimersRef.current.values()) entry.clear(entry.handle);
      autoVerifyTimersRef.current.clear();
    },
    []
  );
  /** G4 patch7（GC）：已接管详情错误区「重新选择当前目标」入口的在场判定。
   *  两类**可证明**形态（patch6「尚未接管」面出口的同族扩展，点击共用既有
   *  preview→route/native 版本 CAS 链）：
   *  ① 绑定死亡 = 最近一次发送的受控拒绝回执带绑定死亡族码（确定零写出，锚已清——
   *     F5 实录：钉窗退出后「重新读取」重建不了绑定，重选是唯一自助恢复路）；
   *  ② 核对受阻 = 已受理行被账本宣告死代际（`runtimeDead: true`，GA 收紧后的判定
   *     同源：只有 Ended 才 Some(true)，未判定/活代际不渲染——与 M3 确认出口同判据）。
   *  互斥不重复：读取失败面已有既有重选入口（native-reselect）→ error 在场时本入口
   *  不渲染；未接管面出口（native-reselect-declined）只在 !owned 渲染；确认终态未知
   *  是归档出口、本入口是重建绑定出口，按形态各出现一次。 */
  const bindingDeadReceipt =
    receipt !== null &&
    receipt.kind === "rejected" &&
    typeof receipt.code === "string" &&
    BINDING_DEAD_RESELECT_CODES.has(receipt.code.trim().toUpperCase());
  const deadAcknowledgedSends = acknowledgedSends.filter((item) =>
    deadActionIds.has(item.actionId)
  );
  const ownedReselectEntry =
    owned &&
    reselectSupported &&
    error === null &&
    (currentRefusal !== null || bindingDeadReceipt || deadAcknowledgedSends.length > 0);

  const stopState = operationState(
    view?.operationDecisions?.stop_session,
    owned && view?.sessionId === sessionId && view.runtimeState === "running",
    writeGateOpen
  );
  const stopAvailable = stopState === "enabled" && view !== null && !stopBlocker;
  // 运行中有草稿仍可排队。上传中或失败的附件也占草稿位，避免误触停止。
  const hasDraft = draft.trim() !== "" || attachments.length > 0;
  // R7（P1-4）：仅不支持/未证/无运行回合时隐藏；已兼容且运行中但临时受阻时保留置灰按钮并给可见说明。
  const stopInlineVisible = sending || stopping || (stopState !== "hidden" && !hasDraft);

  const stopCurrent = async () => {
    if (
      !stopAvailable ||
      view === null ||
      stoppingRef.current ||
      hasUnresolvedAction(sessionId, "stop", sessionId, view.bindingToken, windowIdentity)
    )
      return;
    stoppingRef.current = true;
    setStopping(true);
    clearStopReceipt();
    const actionBinding = view.bindingToken;
    const frozenCapabilityRevision = view.capabilityRevision ?? undefined;
    const frozenObjectRevision = view.objectRevision ?? undefined;
    const actionEpoch = stopActionEpochRef.current;
    const actionId = newNativeActionId();
    stopReceiptActionRef.current = actionId;
    if (
      !addActionAnchor(sessionId, { actionId, kind: "stop", targetId: sessionId, windowIdentity })
    ) {
      stoppingRef.current = false;
      setStopping(false);
      setStopReceiptWithRev(
        {
          kind: "error",
          reason: i18n.t("mobile.openCodeNative.receipt.actionStorageUnavailable"),
        },
        frozenObjectRevision ?? null
      );
      return;
    }
    rememberActionBinding(actionId, actionBinding);
    trackFirstReceipt("stop", actionId);
    const currentReceipt = () =>
      readBindingRef.current === actionBinding &&
      stopReceiptActionRef.current === actionId &&
      (stopActionEpochRef.current === actionEpoch || continuedReceipt("stop", actionId));
    const recordActionConnectivity = beginActionConnectivity();
    try {
      const result = await submitOpenCodeAction(
        {
          actionId,
          sessionId,
          bindingToken: view.bindingToken,
          operation: { kind: "stop_session" },
        },
        // H5 预算对齐：停止等待 = 服务端统一预算 + 余量（OPENCODE_STOP_POST_TIMEOUT_MS）。
        // 预算内服务端必回正式回执；此处超时语义仍是「结果未知，不自动重发」。
        OPENCODE_STOP_POST_TIMEOUT_MS,
        undefined,
        windowIdentity,
        frozenCapabilityRevision,
        frozenObjectRevision
      );
      const current = currentReceipt();
      if (isConclusiveAction(result)) {
        removeConcludedAnchor(sessionId, actionId);
      }
      if (!current) return;
      recordActionConnectivity(result.connectivityStages);
      if (result.state === "settled") {
        setStopReceiptWithRev(
          {
            kind: result.reasonCode === "already_idle" ? "idle" : "interrupted",
          },
          frozenObjectRevision ?? null
        );
      } else if (
        (result.state === "not_sent" && isConclusiveAction(result)) ||
        result.state === "not_accepted"
      ) {
        setStopReceiptWithRev(
          { kind: "error", reason: result.reasonCode ?? "" },
          frozenObjectRevision ?? null
        );
        recordBindingRefusal(result.reasonCode ?? null);
      } else {
        // acknowledged / dispatching / unconfirmed：结果未确认。unconfirmed 的
        // 受控原因词（round_changed / readback_failed）带进回执槽，按「待核对」
        // 如实呈现——不把受控未知渲染成失败，也不宣称停止已生效。
        setStopReceiptWithRev(
          {
            kind: "unknown",
            reasonCode: result.state === "unconfirmed" ? (result.reasonCode ?? null) : null,
          },
          frozenObjectRevision ?? null
        );
      }
      refresh();
    } catch (err) {
      const current = currentReceipt();
      const code = err instanceof ApiError ? nativeErrorCode(err) : null;
      if (current && err instanceof ApiError) {
        recordActionConnectivity(apiErrorConnectivityStages(err));
      }
      const clientError = err instanceof ApiError && err.status !== null && err.status < 500;
      const refused = clientError && isDefiniteRefusal(code);
      if (refused) removeConcludedAnchor(sessionId, actionId);
      if (!current) return;
      if (refused) {
        setStopReceiptWithRev({ kind: "error", reason: code ?? "" }, frozenObjectRevision ?? null);
        if (!isRevisionStaleError(err)) recordBindingRefusal(code);
      } else {
        // 409 也可能来自写出后的存储或传输失败。保留原号核对，避免重复停止下一回合。
        setStopReceiptWithRev({ kind: "unknown" }, frozenObjectRevision ?? null);
      }
      if (clientError) refresh();
    } finally {
      if (stopActionEpochRef.current === actionEpoch) {
        stoppingRef.current = false;
        setStopping(false);
      }
    }
  };

  /** 输入区就地停止键（2026-11-22 用户口径，权威）：
   *  - 触发场景 A：本地投递在途（`sendingRef`）→ 中止本次投递；
   *  - 触发场景 B：原生回合 running 且可停止（`stopAvailable`）→ 终止回合；
   *  - 两者都在 → **同步**都停（各自如实呈现结论，互不掩盖）；
   *  - 两者都不在 → **直接 return，零请求**（不发 stop、不改账本、不弹错误）。
   *
   *  判定顺序按用户规格：先看权威视图 running，再看本地在途闸 `sendingRef`。
   *  中止投递只停**本端等待**，不改写服务端可能已发生的事实：作废本次发送代际
   *  （迟到回执不落槽位），锚与发送锁保留 → 走既有「结果未确认，只读核对」路径，
   *  绝不宣称零写出、绝不自动重发。 */
  const handleInlineStop = (): void => {
    const delivering = sendingRef.current;
    if (!stopInlineVisible) return; // 结构性无行为：按钮本就不该在场
    if (!stopAvailable && !delivering) return; // 双保险：无运行无投递 ⇒ 零请求
    if (delivering) {
      sendAbortRef.current?.abort();
      sendAbortRef.current = null;
      sendEpochRef.current += 1; // 迟到回执作废（锚保留，结果按未确认处理）
      sendingRef.current = false;
      setSending(false);
    }
    if (stopAvailable) void stopCurrent();
  };

  const recoverReselect = async (context: NonNullable<typeof lastCandidateRef.current>) => {
    invalidateRouteSelection();
    reselectCheckRef.current = context.requestId;
    // 重选的候选来源持久登记（不依赖本链结束时点）：该候选落进视图前后的
    // 任何 null→绑定采纳都按「用户重选」隔离，不登记首绑例外。
    userReselectTargetRef.current = {
      sessionId: context.sessionId,
      bindingToken: context.bindingToken,
    };
    userReselectSettledRef.current = null;
    try {
      for (let attempt = 0; attempt < 8; attempt += 1) {
        if (lastCandidateRef.current !== context || context.sessionId !== sessionIdRef.current)
          return;
        try {
          const result = await readOpenCodeReselectReceipt(
            context.sessionId,
            context.requestId,
            context.windowIdentity
          );
          if (lastCandidateRef.current !== context || context.sessionId !== sessionIdRef.current)
            return;
          if (result?.state === "not_applied") {
            setReselectUnconfirmed(false);
            setReselectNotCommitted(true);
            lastCandidateRef.current = null;
            return;
          }
          if (result?.state === "committed") {
            if (!result.current) {
              lastCandidateRef.current = null;
              setReselectUnconfirmed(false);
              setReselectSuperseded(true);
              return;
            }
            if (
              result.current &&
              result.bindingToken === context.bindingToken &&
              (await reselect(result.bindingToken, result.routeVersion))
            ) {
              if (
                lastCandidateRef.current === context &&
                context.sessionId === sessionIdRef.current
              ) {
                setReselectUnconfirmed(false);
                setReceipt(null);
                lastCandidateRef.current = null;
              }
            }
            return;
          }
        } catch {
          // 核对失败时仍可能在途，后续只重读本次回执。
        }
        await new Promise<void>((resolve) => setTimeout(resolve, 500));
      }
    } finally {
      if (reselectCheckRef.current === context.requestId) reselectCheckRef.current = null;
    }
  };

  const chooseCurrentTarget = async () => {
    if (
      reselectingRef.current ||
      (reselectUnconfirmed && lastCandidateRef.current?.sessionId === sessionId)
    )
      return;
    const selectedSession = sessionId;
    const selectedBinding = readBindingRef.current;
    const selectedVersion = view?.routeVersion ?? viewErrorRouteVersion(error);
    const epoch = sendBindingEpochRef.current;
    invalidateRouteSelection();
    reselectingRef.current = true;
    setReselecting(true);
    setReselectError(false);
    setReselectSuperseded(false);
    setReselectUnconfirmed(false);
    setReselectNotCommitted(false);
    lastCandidateRef.current = null;
    const deadline = AbortSignal.timeout(OPENCODE_RESELECT_POST_TIMEOUT_MS);
    try {
      const preview = await previewOpenCodeCandidate(selectedSession, deadline, windowIdentity);
      if (sessionIdRef.current !== selectedSession || sendBindingEpochRef.current !== epoch) return;
      if (
        !window.confirm(
          i18n.t("mobile.openCodeNative.reselectConfirmTarget", {
            directory: preview.candidate.directory,
            service: preview.candidate.serviceId,
            pid: preview.candidate.pid,
          })
        )
      )
        return;
      if (sessionIdRef.current !== selectedSession || sendBindingEpochRef.current !== epoch) return;
      const context = {
        sessionId: selectedSession,
        bindingToken: preview.candidate.bindingToken,
        requestId: newOpenCodeCreateRequestId(),
        windowIdentity,
      };
      lastCandidateRef.current = context;
      // 用户已确认该候选：持久登记来源（pending 拒绝/未提交也不清除——候选若
      // 后来仍经恢复路径落进视图，同样按重选隔离，绝不冒充首绑）。
      userReselectTargetRef.current = {
        sessionId: context.sessionId,
        bindingToken: context.bindingToken,
      };
      userReselectSettledRef.current = null;
      await enterOpenCodeNative(
        selectedSession,
        preview.previousRoute === undefined
          ? selectedBinding
          : (preview.previousRoute?.bindingToken ?? null),
        preview.previousRoute === undefined
          ? selectedVersion
          : (preview.previousRoute?.routeVersion ?? null),
        preview.previewToken,
        deadline,
        OPENCODE_RESELECT_POST_TIMEOUT_MS,
        context.requestId,
        context.windowIdentity
      );
      if (lastCandidateRef.current !== context || sessionIdRef.current !== selectedSession) return;
      setReselectUnconfirmed(true);
      void recoverReselect(context);
    } catch (e) {
      if (sessionIdRef.current !== selectedSession || sendBindingEpochRef.current !== epoch) return;
      const context = lastCandidateRef.current;
      if (
        context &&
        (deadline.aborted ||
          isAbortError(e) ||
          !(e instanceof ApiError) ||
          e.status === null ||
          e.status >= 500 ||
          [OC_RESPONSE_INVALID_MARKER, "OC_STORE_FAILED"].includes(String(e.data?.reasonCode)))
      ) {
        setReselectUnconfirmed(true);
        void recoverReselect(context);
      } else {
        setReselectError(true);
      }
    } finally {
      reselectingRef.current = false;
      if (sessionIdRef.current === selectedSession) setReselecting(false);
    }
  };

  /** B1（只读恢复态的逐窗重选）：**只有用户点按钮**才拉候选；preview 不传旧
   *  windowIdentity（undefined）——后端按同会话当前唯一活窗签发候选；多窗/无窗
   *  由后端受控 409，这里只显示「需显式选择/稍后重试」，不自动选、不重试。
   *  confirm 展示候选目录/服务/pid 后，确认携带 previewToken 与候选返回的新
   *  windowIdentity；成功后回调上层把 selected 换成同 id + 新窗的 live 行。
   *  旧窗身份/旧锚/旧内容全程保持原命名空间，绝不按裸 SID 静默切换。 */
  const reselectDetachedWindow = async () => {
    if (reselectingRef.current) return;
    const selectedSession = sessionId;
    const epoch = sendBindingEpochRef.current;
    invalidateRouteSelection();
    reselectingRef.current = true;
    setReselecting(true);
    setDetachedReselectError(false);
    const deadline = AbortSignal.timeout(OPENCODE_RESELECT_POST_TIMEOUT_MS);
    try {
      // 不传旧 windowIdentity：让后端按当前唯一活窗给候选。
      const preview = await previewOpenCodeCandidate(selectedSession, deadline, undefined);
      if (sessionIdRef.current !== selectedSession || sendBindingEpochRef.current !== epoch) return;
      const newIdentity = preview.candidate.windowIdentity;
      if (!newIdentity) {
        // 旧后端契约不返回候选窗口身份：无法安全逐窗替换，按需显式选择处理。
        setDetachedReselectError(true);
        return;
      }
      if (
        !window.confirm(
          i18n.t("mobile.openCodeNative.reselectConfirmTarget", {
            directory: preview.candidate.directory,
            service: preview.candidate.serviceId,
            pid: preview.candidate.pid,
          })
        )
      )
        return;
      if (sessionIdRef.current !== selectedSession || sendBindingEpochRef.current !== epoch) return;
      const requestId = newOpenCodeCreateRequestId();
      await enterOpenCodeNative(
        selectedSession,
        null,
        null,
        preview.previewToken,
        deadline,
        OPENCODE_RESELECT_POST_TIMEOUT_MS,
        requestId,
        newIdentity
      );
      if (sessionIdRef.current !== selectedSession || sendBindingEpochRef.current !== epoch) return;
      // 正式状态权威源 = 后端受理回执；只通知上层换窗，绝不冒充当前目标已生效。
      onWindowIdentityChanged?.(newIdentity);
      refresh();
    } catch {
      if (sessionIdRef.current !== selectedSession || sendBindingEpochRef.current !== epoch) return;
      setDetachedReselectError(true);
    } finally {
      reselectingRef.current = false;
      if (sessionIdRef.current === selectedSession) setReselecting(false);
    }
  };

  const retryAgentRead = () => {
    agentFetchSeqRef.current += 1;
    setAgentReadStale(true);
    refresh();
  };

  const modeActivityKnownIdle =
    view?.runtimeState === "ready" ||
    view?.runtimeState === "idle" ||
    view?.runtimeState?.startsWith("idle:") === true;
  const modeSelectable =
    modeActivityKnownIdle &&
    agentView !== null &&
    (agentView.current !== null || agentView.unspecified === true) &&
    failedAgentReadScope !== bindingScope &&
    !agentReadStale;
  const switchAgent = async () => {
    if (
      !owned ||
      view === null ||
      !agentChoice ||
      !modeSelectable ||
      agentChoice === agentView.current ||
      agentSwitching ||
      agentSwitchingRef.current ||
      agentReadStale ||
      pendingAgentSwitchReadRef.current !== null ||
      !writeGateOpen ||
      modeLocked ||
      hasUnresolvedAction(sessionId, "set_agent", sessionId, view.bindingToken, windowIdentity)
    )
      return;
    if (
      operationState(view.operationDecisions?.set_agent, true, true) !== "enabled" ||
      !agentView?.options.some((option) => option.id === agentChoice)
    )
      return;
    agentSwitchingRef.current = true;
    setAgentSwitching(true);
    setAgentNotice(null);
    setAgentError(false);
    setAgentPendingProof(null);
    setAgentReadStale(false);
    const actionBinding = view.bindingToken;
    const frozenCapabilityRevision = view.capabilityRevision ?? undefined;
    const actionEpoch = agentActionEpochRef.current;
    const actionId = newNativeActionId();
    if (
      !addActionAnchor(sessionId, {
        actionId,
        kind: "set_agent",
        targetId: agentChoice,
        windowIdentity,
      })
    ) {
      agentSwitchingRef.current = false;
      setAgentSwitching(false);
      setAgentNotice(i18n.t("mobile.openCodeNative.receipt.actionStorageUnavailable"));
      return;
    }
    rememberActionBinding(actionId, actionBinding);
    trackFirstReceipt("mode", actionId, agentChoice);
    const currentReceipt = () =>
      readBindingRef.current === actionBinding &&
      (agentActionEpochRef.current === actionEpoch || continuedReceipt("mode", actionId));
    const recordActionConnectivity = beginActionConnectivity();
    try {
      const result = await submitOpenCodeAction(
        {
          actionId,
          sessionId,
          bindingToken: view.bindingToken,
          operation: { kind: "set_agent", agent: agentChoice },
        },
        undefined,
        undefined,
        windowIdentity,
        frozenCapabilityRevision
      );
      const current = currentReceipt();
      if (isConclusiveAction(result)) {
        removeConcludedAnchor(sessionId, actionId);
      }
      if (!current) return;
      recordActionConnectivity(result.connectivityStages);
      if (
        result.state === "settled" &&
        (result.reasonCode === "agent_switched" || result.reasonCode === "agent_configured")
      ) {
        // R3-slim：成功不再挂常驻回执——下拉框随 `agentView.current` 更新即为结果；
        // 只保留失败原因（就地显示在模式行）。
        refreshSettledMode(actionBinding, agentChoice);
      } else if (
        result.state === "unconfirmed" &&
        (result.reasonCode === "result_unproven" || result.reasonCode === "readback_failed")
      ) {
        // P3-1d 受控未知：2xx 未在下一回合消息流水见到目标 agent（result_unproven），
        // 或服务端应答无法证实已生效（readback_failed）——请求已发出，但**不**宣称
        // 已切换、也不渲染成失败；只提示「待下一回合确认 / 需核对」。
        setAgentPendingProof(result.reasonCode);
        refresh();
      } else {
        setAgentError(true);
      }
    } catch (err) {
      const current = currentReceipt();
      const code = err instanceof ApiError ? nativeErrorCode(err) : null;
      if (current && err instanceof ApiError) {
        recordActionConnectivity(apiErrorConnectivityStages(err));
      }
      if (
        err instanceof ApiError &&
        err.status !== null &&
        err.status < 500 &&
        isDefiniteRefusal(code)
      ) {
        removeConcludedAnchor(sessionId, actionId);
      }
      if (!current) return;
      if (err instanceof ApiError && err.status !== null && err.status < 500) {
        if (isRevisionStaleError(err)) {
          refresh();
        } else if (code === "OC_ACTION_CONFLICT") {
          // 「等当前回合结束再切换」是可执行的失败原因：放失败槽就地显示。
          setAgentNotice(i18n.t("mobile.openCodeNative.mode.modeBusy"));
        } else {
          setAgentError(true);
        }
      } else {
        setAgentError(true);
      }
    } finally {
      if (agentActionEpochRef.current === actionEpoch) {
        agentSwitchingRef.current = false;
        setAgentSwitching(false);
      }
    }
  };

  let stopCopy: string | null = null;
  if (stopReceipt !== null) {
    if (stopReceipt.kind === "interrupted")
      stopCopy = i18n.t("mobile.openCodeNative.stop.interrupted");
    else if (stopReceipt.kind === "idle") stopCopy = i18n.t("mobile.openCodeNative.stop.idle");
    else if (stopReceipt.kind === "unknown") {
      // P3-1d 受控未知：按 reasonCode 如实区分「原回合已被替换」与「未读回终态」——
      // 都是「已发出、结果待核对」，绝不写成「已停止」或「失败」。
      stopCopy =
        stopReceipt.reasonCode === "round_changed"
          ? i18n.t("mobile.openCodeNative.stop.roundChanged")
          : stopReceipt.reasonCode === "readback_failed"
            ? i18n.t("mobile.openCodeNative.stop.readbackFailed")
            : i18n.t("mobile.openCodeNative.stop.unknown");
    } else if (stopReceipt.kind === "verifiedNotSent")
      stopCopy = i18n.t("mobile.openCodeNative.stop.verifiedNotSent");
    else {
      const key = stopReceipt.reason ? nativeErrorKey(stopReceipt.reason) : null;
      stopCopy = i18n.t("mobile.openCodeNative.stop.failed", {
        reason: key ? i18n.t(key) : stopReceipt.reason || "unknown",
      });
    }
  }

  const currentMode =
    agentViewApplicable && agentView && agentView.options.length > 0
      ? (agentView.options.find((option) => option.id === agentView.current)?.name ??
        agentView.current ??
        (agentView.unspecified === true ? i18n.t("mobile.openCodeNative.mode.unspecified") : "?"))
      : null;
  const modelSummary = agentView?.model
    ? [agentView.model.providerID, agentView.modelName ?? agentView.model.id]
        .filter(Boolean)
        .join(" · ")
    : "";
  const modeLabel = i18n.t("mobile.openCodeNative.mode.modeCurrent", { agent: currentMode });
  const queueControl =
    view?.readCapabilities?.readOutbox === true && readBinding ? outboxControl : null;
  const queueControlBlocked =
    queueControl &&
    (queueControl.paused ? windowWriteBlocked || !queueControl.canResume : !queueControl.canPause);
  const modeSummary = [modeLabel, modelSummary].filter(Boolean).join(" · ");
  const modeReceipts = (
    <>
      {agentError && (
        <span
          role="status"
          data-testid="native-mode-error"
          className="shrink-0 text-[var(--status-danger)]"
        >
          {i18n.t("mobile.openCodeNative.mode.modeError")}
        </span>
      )}
      {/* P3-1d 受控未知：已发出但待下一回合确认（result_unproven）或应答无法
                证实已生效（readback_failed）——中性呈现，不冒充「已切换」/「失败」。 */}
      {agentPendingProof !== null && (
        <span
          role="status"
          data-testid="native-mode-unconfirmed"
          data-reason={agentPendingProof}
          className="shrink-0 text-[var(--mut)]"
        >
          {i18n.t(
            agentPendingProof === "result_unproven"
              ? "mobile.openCodeNative.mode.switchUnconfirmed"
              : "mobile.openCodeNative.mode.switchReadbackPending"
          )}
        </span>
      )}
      {agentReadStale && (
        <span
          role="status"
          data-testid="native-mode-read-stale"
          className="shrink-0 text-[var(--mut)]"
        >
          {i18n.t("mobile.openCodeNative.mode.readStale")}
          <button type="button" className={SMALL_BUTTON} onClick={retryAgentRead}>
            {i18n.t("mobile.openCodeNative.retry")}
          </button>
        </span>
      )}
      {/* 模式切换**在途**：就地一句「切换中，通常几秒内完成」，不写「未确认」、
                不催核对（2026-11-22 现场：1–2 秒的正常等待被显示成不能处理）。 */}
      {actionAnchors.some((item) => item.kind === "set_agent" && isInFlightRow(item)) && (
        <span
          role="status"
          data-testid="native-mode-inflight"
          className="shrink-0 text-[var(--mut)]"
        >
          {i18n.t("mobile.openCodeNative.unresolvedActions.inFlight", {
            kind: i18n.t("mobile.openCodeNative.unresolvedActions.setAgent"),
          })}
        </span>
      )}
      {agentNotice !== null && (
        <span
          role="status"
          data-testid={
            agentNotice === i18n.t("mobile.openCodeNative.receipt.actionStorageUnavailable")
              ? "native-mode-error"
              : "native-mode-busy"
          }
          className="shrink-0 text-[var(--mut)]"
        >
          {agentNotice}
        </span>
      )}
    </>
  );

  const archiveBlocked = Boolean(
    error ||
    windowDetached ||
    bindingRefused ||
    ownedReselectEntry ||
    reselectError ||
    detachedReselectError ||
    previousDispatch ||
    unresolved ||
    unresolvedAnchorRows.length ||
    view?.inbox.some((item) => item.retractBlock === "revoked_pending") ||
    outboxControl?.needsReview ||
    receipt?.kind === "rejected" ||
    receipt?.kind === "notAccepted" ||
    receipt?.kind === "notSent" ||
    agentError ||
    stopReceipt?.kind === "error" ||
    (view && ((!sendAllowed && !staleView) || pendingRows.length > 0))
  );
  // 复联不触发自动读取。用户可在当前提示处核对原窗，读错或绑定失效时沿用已有入口。
  const messageRetry =
    staleView &&
    !windowDetached &&
    !readFailed &&
    readBinding?.trim() &&
    !bindingRefused &&
    !identityRefused &&
    !reselecting ? (
      <button
        type="button"
        data-testid="native-messages-retry"
        onClick={refresh}
        className={SMALL_BUTTON}
      >
        {i18n.t("mobile.openCodeNative.retry")}
      </button>
    ) : null;
  const archiveScope = JSON.stringify([
    bindingScope,
    pairingEpoch,
    view?.revision,
    view?.capabilityRevision,
    view?.objectRevision,
    view?.previousDispatchRevision,
  ]);
  const archiveEntry =
    windowIdentity &&
    readBinding &&
    owned &&
    bindingBound &&
    !windowWriteBlocked &&
    !bindingRefused &&
    !readFailed &&
    !sharedWindowScope ? (
      <OpenCodeArchiveReview
        mobile
        key={archiveScope}
        request={(revision) => {
          if (currentPairingEpoch() !== pairingEpoch) throw Error("pairing changed");
          return reviewRevokedArchive(sessionId, windowIdentity, readBinding, revision);
        }}
        onArchived={() => {
          refresh();
          syncActionAnchors();
          setArchiveRefresh((n) => n + 1);
        }}
      />
    ) : (
      <p className="mb-1 text-xs text-[var(--mut)]" data-testid="oc-archive-desktop">
        {i18n.t("mobile.openCodeNative.archive.desktop")}
      </p>
    );
  return (
    <div
      data-testid="opencode-native-panel"
      data-route={owned ? "opencode_native" : "unclaimed"}
      data-window-detached={windowDetached ? "true" : undefined}
      data-receipt-kind={receipt?.kind}
      className="shrink-0 border-t border-[var(--cb)] px-3 py-2"
    >
      {/* B1（重开 TUI 窗口的只读恢复态）：原窗已关闭，正文/锚/本地草稿保持原
          windowIdentity 只读呈现，绝不与新窗混用；只有显式「重新选择窗口」才
          拉候选（预览多窗由后端 409，这里显示需显式选择/稍后重试，不自动选）。 */}
      {windowDetached && (
        <div
          data-testid="native-window-detached"
          role="note"
          className="mb-2 rounded-lg border border-[var(--status-warn)]/40 bg-[var(--status-warn)]/10 px-2 py-1.5 text-xs text-[var(--status-warn)]"
        >
          <p>{i18n.t("mobile.openCodeNative.windowDetached")}</p>
          <button
            type="button"
            data-testid="outbox-reselect-window"
            className={SMALL_BUTTON}
            disabled={reselecting}
            onClick={() => void reselectDetachedWindow()}
          >
            {i18n.t("mobile.openCodeNative.reselectWindow")}
          </button>
          {detachedReselectError && (
            <p role="status" data-testid="native-window-detached-error">
              {i18n.t("mobile.openCodeNative.windowDetachedRetry")}
            </p>
          )}
        </div>
      )}
      {staleView && !windowDetached && !readFailed && view && !staleEmpty && (
        <p data-testid="native-window-stale" role="status" className={RECEIPT_NEUTRAL}>
          {i18n.t("mobile.openCodeNative.windowStale")}
          {messageRetry}
        </p>
      )}
      {sharedSession && (
        <p role="status" className="mb-2 rounded-xl border border-[var(--bd)] px-3 py-2 text-sm">
          {i18n.t("mobile.openCodeNative.sharedSession")}
        </p>
      )}
      {/* R3-slim 会话级诊断收纳：只有确实存在诊断价值（绑定未确认 / 未认领 / 能力告警 /
          交回入口）时才出现这一个紧凑入口。健康会话**不渲染**公告与外框——正常态主聊天页
          只留正文、输入和当下可用的操作。会话级**阻断**仍单独挂在输入区旁（见下方 composer
          前），只解释一次。 */}
      {hasDiagnostics && (
        <div
          data-testid="native-connection-details"
          className="mb-2 rounded-xl border border-[var(--bd)] bg-[var(--cd)] px-3 py-2 text-xs"
        >
          <button
            type="button"
            data-testid="native-connection-details-toggle"
            aria-expanded={connectionDetailsOpen}
            onClick={() => setConnectionDetailsOpen((v) => !v)}
            className={SMALL_BUTTON}
          >
            {connectionDetailsOpen ? (
              <ChevronDown size={13} className="inline align-[-2px]" />
            ) : (
              <ChevronRight size={13} className="inline align-[-2px]" />
            )}
            <span className="ml-1">{i18n.t("mobile.openCodeNative.route.detailsToggle")}</span>
          </button>
          <div hidden={!connectionDetailsOpen}>
            {/* 路由声明：**已接管**属正常态，不再公告（R3-slim）；只有「未接管」才需要
              一句说明——它解释了为什么当前只读、下一步点什么。 */}
            {!owned && (
              <p data-testid="native-route-notice" className="mt-1.5 text-[var(--tx)]">
                {i18n.t("mobile.openCodeNative.route.unclaimed")}
              </p>
            )}
            {!allowLegacy && view?.routeReasonCode === "legacy_pending" && (
              <FrozenLegacyPending key={sessionId} sessionId={sessionId} />
            )}
            {/* D-N5-3：路由行仍 active 但本端被拒（候选重启+换代后旧绑定不可再生 →
              认领被拒）——读取失败区的重选入口不再可达，这里补一个常驻显式出口：
              预览→确认→携带候选凭据重选；死亡代际由服务端豁免旧绑定比对后登记新绑定。
              仅挂被拒面（legacy_pending），未接入（routeState=none）与只读归属未证不挂。 */}
            {!owned &&
              view !== null &&
              reselectSupported &&
              (view.routeReasonCode === "legacy_pending" ||
                (!allowLegacy && view.routeReasonCode === "returned_to_legacy")) &&
              view.routeVersion !== null &&
              view.routeVersion !== undefined &&
              view.bindingToken !== null &&
              view.bindingToken !== undefined && (
                <div className="mt-1 flex flex-wrap items-center gap-2">
                  <button
                    type="button"
                    data-testid="native-reselect-declined"
                    className={SMALL_BUTTON}
                    disabled={reselecting}
                    onClick={() => void chooseCurrentTarget()}
                  >
                    {i18n.t("mobile.openCodeNative.reselect")}
                  </button>
                  {reselectUnconfirmed && (
                    <p role="status">
                      {i18n.t("mobile.openCodeNative.reselectUnconfirmed")}{" "}
                      <button
                        type="button"
                        className="underline"
                        onClick={() => {
                          const context = lastCandidateRef.current;
                          if (context) void recoverReselect(context);
                        }}
                      >
                        {i18n.t("mobile.openCodeNative.reselectCheckRequest")}
                      </button>
                    </p>
                  )}
                  <span className="text-[var(--mut)]">
                    {i18n.t("mobile.openCodeNative.route.declinedReselectHint")}
                  </span>
                </div>
              )}
            {owned && routeReason !== null && (
              <p className="mt-0.5 text-[var(--mut)]">{routeReason}</p>
            )}
            {owned && (view?.serviceId !== undefined || view?.serviceUrl !== undefined) && (
              <p data-testid="native-fixed-service" className="mt-0.5 text-[var(--mut)]">
                {i18n.t("mobile.openCodeNative.route.fixedService", {
                  service: view?.serviceId ?? "?",
                  pid: view?.servicePid ?? "?",
                  url: view?.serviceUrl ?? "?",
                })}
              </p>
            )}
            {(view?.routeReasonCode === "OC_BINDING_KEY_UNAVAILABLE" || s6KeyUnavailable) && (
              <div
                data-testid="native-binding-key-unavailable"
                className="mt-1.5 rounded border border-amber-500/40 bg-amber-500/10 p-2 text-xs"
              >
                <p className="text-[var(--tx)]">
                  {i18n.t("mobile.openCodeNative.route.bindingKey.unavailable")}
                </p>
                <button
                  type="button"
                  data-testid="native-binding-key-retry"
                  disabled={bindingKeyRetryBusy}
                  onClick={() => void handleRetryBindingKey()}
                  className={`${SMALL_BUTTON} mt-1`}
                >
                  {i18n.t("mobile.openCodeNative.route.bindingKey.retry")}
                </button>
                {bindingKeyRetryMsg && (
                  <p data-testid="native-binding-key-retry-msg" className="mt-1 text-[var(--mut)]">
                    {bindingKeyRetryMsg}
                  </p>
                )}
              </div>
            )}
            {activeConnectivityStages.length > 0 && (
              <ConnectivityStagesBlock stages={activeConnectivityStages} />
            )}
            {owned && view && physicalEvidence && (
              <WindowsAdmissionEvidenceBlock
                view={view}
                writeGateOpen={writeGateOpen}
                readFailed={readFailed || windowWriteBlocked}
                agentReadFailed={
                  !agentViewApplicable || !readBinding || failedAgentReadScope === bindingScope
                }
                evidence={physicalEvidence}
                variant={view.admissionEvidence ? "physical_v2" : "windows"}
              />
            )}
            {owned &&
              view?.attributionTrack !== "physical_v2" &&
              !view?.admissionEvidence &&
              view?.macosAdmissionEvidence && (
                <MacosAdmissionEvidenceBlock
                  evidence={view.macosAdmissionEvidence}
                  stale={readFailed || windowWriteBlocked}
                />
              )}
            {owned &&
              view?.readCapabilities?.reconnectCommand === true &&
              view?.serviceUrl !== undefined &&
              view?.directory !== undefined && (
                <div className="mt-0.5 text-xs">
                  {/* M2：「必须重连归属才成立」只对**未绑定态**（桌面门在场、且原因不是
                  服务身份拒绝——身份失败重连解不掉）成立；普通启动已自动核验时
                  不再矛盾宣称。命令全文保留为诊断信息（规格 §3：放连接详情）。 */}
                  {bindingRequired && !bindingBound && !identityRefused && (
                    <p className="text-[var(--mut)]">
                      {i18n.t("mobile.openCodeNative.route.reconnectHint")}
                    </p>
                  )}
                  {/* R3 复审 F2：命令全文只在这里（详情收纳区），绑定门不再重复展示 */}
                  <code className="mt-1 block break-all text-[var(--mut)]">
                    {desktopReconnectCommand(view)}
                  </code>
                  <div className="mt-1 flex flex-wrap items-center gap-2">
                    <button
                      type="button"
                      data-testid="native-copy-reconnect"
                      className={SMALL_BUTTON}
                      onClick={() => {
                        const command = desktopReconnectCommand(view);
                        void navigator.clipboard?.writeText(command).then(
                          () => setReconnectCopied(true),
                          () => setReconnectCopied(false)
                        );
                      }}
                    >
                      {i18n.t("mobile.openCodeNative.route.copyReconnect")}
                    </button>
                    {/* 重新检测：命令执行、桌面连上后回到这里再确认绑定 */}
                    <button
                      type="button"
                      data-testid="native-bind-refresh"
                      className={SMALL_BUTTON}
                      onClick={() => refresh()}
                    >
                      {i18n.t("mobile.openCodeNative.route.bindingRefresh")}
                    </button>
                    {reconnectCopied && (
                      <span role="status" className="ml-1 text-[var(--mut)]">
                        {i18n.t("mobile.openCodeNative.route.reconnectCopied")}
                      </span>
                    )}
                  </div>
                </div>
              )}
            {view?.routeReasonCode && !readOnlyNative && (
              <p>
                {i18n.t(
                  view.routeReasonCode === "OC_CONTRACT_MISSING" ||
                    view.routeReasonCode === "OC_COMMAND_UNSUPPORTED" ||
                    view.routeReasonCode === "OC_FORM_UNSUPPORTED" ||
                    view.routeReasonCode === "OC_ANSWER_UNSUPPORTED"
                    ? "mobile.openCodeNative.route.unclaimedReasonContract"
                    : isOwnershipRefusalCode(view.routeReasonCode)
                      ? "mobile.openCodeNative.route.unclaimedReasonOwnership"
                      : view.routeReasonCode.toLowerCase().includes("legacy") ||
                          view.routeReasonCode.toLowerCase().includes("pending")
                        ? "mobile.openCodeNative.route.unclaimedReason"
                        : "mobile.openCodeNative.route.unclaimedReasonGeneric"
                )}
              </p>
            )}
            {/* R3 能力告警/兼容详情也收进连接详情（默认收起），不再常驻主聊天页 */}
            <p
              data-testid="native-limitations"
              className="mt-1.5 rounded-lg bg-[var(--status-warn)]/10 px-2 py-1.5 text-xs text-[var(--status-warn)]"
            >
              {i18n.t("mobile.openCodeNative.limitations")}
            </p>
            <div className="mt-1.5 flex flex-wrap items-center gap-2">
              {allowLegacy && (
                <button
                  type="button"
                  data-testid="native-return-legacy"
                  disabled={returning}
                  onClick={() => void handleReturnLegacy()}
                  className={SMALL_BUTTON}
                >
                  {returning
                    ? i18n.t("mobile.openCodeNative.route.returning")
                    : i18n.t("mobile.openCodeNative.route.returnLegacy")}
                </button>
              )}
              {view !== null && (
                <span className="text-[var(--mut)]">
                  {i18n.t("mobile.openCodeNative.runtime", { state: view.runtimeState })}
                </span>
              )}
            </div>
            {returnError !== null && (
              <p data-testid="native-return-error" className={RECEIPT_ERR}>
                {returnError}
              </p>
            )}
            {/* 两步确认（评审 Blocker 2）：只在后端明确报告「有换代前无法核对的动作时出现；
            文案必须写明**重复发送风险**，不得静默强推。 */}
            {allowLegacy && forceOffer !== null && (
              <div
                data-testid="native-force-offer"
                className="mt-1.5 rounded-lg border border-[var(--status-warn)]/40 bg-[var(--status-warn)]/10 px-2 py-1.5 text-xs"
              >
                <p data-testid="native-force-copy" className="text-[var(--status-warn)]">
                  {i18n.t("mobile.openCodeNative.route.forceOffer", { n: forceOffer })}
                </p>
                <div className="mt-1 flex flex-wrap items-center gap-2">
                  <button
                    type="button"
                    data-testid="native-force-confirm"
                    disabled={returning}
                    onClick={() => void handleReturnLegacy(true)}
                    className={SMALL_BUTTON}
                  >
                    {i18n.t("mobile.openCodeNative.route.forceConfirm")}
                  </button>
                  <button
                    type="button"
                    data-testid="native-force-cancel"
                    disabled={returning}
                    onClick={() => setForceOffer(null)}
                    className={SMALL_BUTTON}
                  >
                    {i18n.t("mobile.openCodeNative.route.forceCancel")}
                  </button>
                </div>
              </div>
            )}
          </div>
        </div>
      )}

      {/* 会话级停止**不再单独成按钮**：用户口径是「只有一个键」——运行中由输入区的
          发送键就地变成停止键（`native-stop`）。这里只保留停止动作的回执，
          避免同屏出现两个「停止」控件。 */}
      {stopReceipt !== null && (
        <div className="mb-2 flex flex-wrap items-center gap-2">
          <span
            role="status"
            data-testid="native-stop-result"
            className={
              // 受控未知（unknown）用中性样式：它是「待核对」，不是失败；
              // 只有确定失败（error）才用红色错误样式。
              stopReceipt.kind === "error" ? RECEIPT_ERR : RECEIPT_NEUTRAL
            }
          >
            {stopCopy}
          </span>
          <button
            type="button"
            data-testid="native-stop-dismiss"
            onClick={clearStopReceipt}
            className={SMALL_BUTTON}
          >
            {i18n.t("mobile.openCodeNative.unresolvedActions.dismissCheck")}
          </button>
        </div>
      )}
      {agentViewApplicable &&
        agentReadStale &&
        (agentView === null || agentView.options.length === 0) && (
          <div role="status" data-testid="native-mode-read-stale">
            {i18n.t("mobile.openCodeNative.mode.readStale")}
            <button type="button" className={SMALL_BUTTON} onClick={retryAgentRead}>
              {i18n.t("mobile.openCodeNative.retry")}
            </button>
          </div>
        )}
      {(currentMode !== null || queueControl) && (
        <div data-testid="native-mode" className="text-xs">
          <dialog
            key={JSON.stringify([bindingScope, windowWriteBlocked])}
            ref={modeDialog}
            aria-label={i18n.t("mobile.sessionOptions.title")}
            className="composer-mode-dialog m-auto overflow-hidden p-0 text-[var(--tx)] backdrop:bg-black/40"
            onClose={() => setModeOpen(false)}
          >
            <div className="flex min-h-0 flex-col">
              <header className="session-options-head">
                <strong>{i18n.t("mobile.sessionOptions.title")} · OpenCode</strong>
              </header>
              <div className="session-options-identity break-all">{sessionId}</div>
              <div className="session-options-fields">
                {windowWriteBlocked && (
                  <p role="status">
                    {i18n.t(
                      windowDetached
                        ? "mobile.openCodeNative.windowDetached"
                        : "mobile.openCodeNative.windowStale"
                    )}
                  </p>
                )}
                {agentViewApplicable && agentView !== null && agentView.options.length > 0 && (
                  <>
                    <span className="break-all">{currentMode}</span>
                    <select
                      data-testid="native-mode-select"
                      aria-label={i18n.t("mobile.openCodeNative.mode.modeTitle")}
                      value={agentChoice}
                      disabled={
                        !modeSelectable ||
                        !owned ||
                        operationState(view?.operationDecisions?.set_agent, true, true) !==
                          "enabled" ||
                        !writeGateOpen ||
                        agentSwitching ||
                        sending ||
                        stopping
                      }
                      onChange={(event) => setAgentChoice(event.target.value)}
                      className="min-w-0 shrink rounded border border-[var(--bd)] bg-[var(--cd)] px-1 py-0.5"
                    >
                      {agentChoice === "" && (
                        <option value="" disabled>
                          {currentMode}
                        </option>
                      )}
                      {agentView.options.map((option) => (
                        <option key={option.id} value={option.id}>
                          {option.name}
                        </option>
                      ))}
                    </select>
                    {agentView.model !== undefined && agentView.model !== null && (
                      <span
                        data-testid="native-model"
                        data-provider={agentView.model.providerID}
                        data-model={agentView.model.id}
                        title={i18n.t("mobile.openCodeNative.mode.modelReadOnly")}
                        className="min-w-0 break-all text-[var(--mut)]"
                      >
                        {agentView.model.providerID} · {agentView.modelName ?? agentView.model.id} ·{" "}
                        {i18n.t("mobile.openCodeNative.mode.modelReadOnly")}
                      </span>
                    )}
                    {modeOpen && modeReceipts}
                  </>
                )}
                {agentViewApplicable &&
                  agentView !== null &&
                  agentView.options.length > 0 &&
                  view !== null &&
                  modeLocked &&
                  (() => {
                    const blockedAnchor = blockedModeAnchor;
                    const busy = originalBusy.get(blockedAnchor.actionId);
                    return (
                      <div
                        data-testid="native-mode-switch-blocked"
                        role="status"
                        className="mt-2 flex flex-col gap-1.5 border-t border-[var(--bd)] pt-2 text-xs text-[var(--tx)]"
                      >
                        {blockedAnchor && originalWindowSource(blockedAnchor, windowIdentity) ? (
                          <>
                            <p>
                              {i18n.t(
                                blockedAnchor.ledger?.state === "dispatching"
                                  ? "mobile.openCodeNative.unresolvedActions.originalDispatching"
                                  : "mobile.openCodeNative.unresolvedActions.originalWindow"
                              )}
                            </p>
                            {anchorChecks[blockedAnchor.actionId] && (
                              <p>{anchorCheckCopy(anchorChecks[blockedAnchor.actionId])}</p>
                            )}
                            {renderUnknownConfirmation(blockedAnchor)}
                          </>
                        ) : (
                          <p>{i18n.t("mobile.openCodeNative.mode.switchBlockedByUnresolved")}</p>
                        )}
                        {blockedAnchor && (
                          <div className="flex flex-wrap items-center gap-2">
                            <button
                              type="button"
                              data-testid="native-mode-blocked-verify"
                              disabled={!!busy || anchorVerifying === blockedAnchor.actionId}
                              onClick={() => void handleAnchorVerify(blockedAnchor)}
                              className={SMALL_BUTTON}
                            >
                              {busy === "verify" || anchorVerifying === blockedAnchor.actionId
                                ? i18n.t("mobile.openCodeNative.unresolvedActions.verifying")
                                : i18n.t("mobile.openCodeNative.unresolvedActions.verify")}
                            </button>
                            {blockedModeAnchor?.ledger?.state !== "dispatching" && (
                              <button
                                type="button"
                                data-testid="native-mode-blocked-abandon"
                                disabled={!!busy || abandonAnchorBusy === blockedAnchor.actionId}
                                onClick={() => void handleAbandonAnchorRow(blockedAnchor)}
                                className={SMALL_BUTTON}
                              >
                                {busy === "abandon" || abandonAnchorBusy === blockedAnchor.actionId
                                  ? i18n.t("mobile.openCodeNative.unresolvedActions.abandoning")
                                  : i18n.t("mobile.openCodeNative.unresolvedActions.abandon")}
                              </button>
                            )}
                            {abandonAnchorError?.actionId === blockedAnchor.actionId && (
                              <p role="status" className="w-full text-[var(--err)]">
                                {abandonAnchorError.text}
                              </p>
                            )}
                          </div>
                        )}
                      </div>
                    );
                  })()}
                {queueControl && (
                  <div className="mt-2 flex flex-wrap items-center gap-2 border-t border-[var(--bd)] pt-2">
                    <button
                      type="button"
                      data-testid="session-options-outbox-pause"
                      disabled={queueControl.busy || Boolean(queueControlBlocked)}
                      onClick={queueControl.toggle}
                      className="rounded-full bg-[var(--cd)] px-2.5 py-1 text-xs text-[var(--tx)] disabled:opacity-40"
                    >
                      {i18n.t(
                        queueControl.paused
                          ? "mobile.openCodeNative.outbox.resume"
                          : "mobile.openCodeNative.outbox.pause"
                      )}
                    </button>
                    {queueControl.paused && (
                      <span className="text-xs text-[var(--mut)]">
                        {i18n.t("mobile.openCodeNative.outbox.pausedInline")}
                      </span>
                    )}
                    {queueControlBlocked && (
                      <span role="status" className="text-xs text-[var(--mut)]">
                        {i18n.t(
                          queueControl.busy
                            ? "mobile.openCodeNative.outbox.controlBusy"
                            : "mobile.openCodeNative.outbox.controlBlocked"
                        )}
                      </span>
                    )}
                  </div>
                )}
              </div>
              <footer className="session-options-foot">
                <button
                  type="button"
                  className="session-options-quiet"
                  onClick={() => modeDialog.current?.close()}
                >
                  {i18n.t("settings.close")}
                </button>
                {agentViewApplicable && agentView !== null && agentView.options.length > 0 && (
                  <button
                    type="button"
                    data-testid="native-mode-switch"
                    className="session-options-primary"
                    disabled={
                      !owned ||
                      operationState(view?.operationDecisions?.set_agent, true, true) !==
                        "enabled" ||
                      !writeGateOpen ||
                      agentSwitching ||
                      agentReadStale ||
                      !modeSelectable ||
                      modeLocked ||
                      sending ||
                      stopping ||
                      !agentView.options.some((option) => option.id === agentChoice) ||
                      agentChoice === agentView.current
                    }
                    onClick={() => void switchAgent()}
                  >
                    {i18n.t("mobile.openCodeNative.mode.modeSwitch")}
                  </button>
                )}
              </footer>
            </div>
          </dialog>
          {!modeOpen &&
            agentViewApplicable &&
            agentView !== null &&
            agentView.options.length > 0 &&
            modeReceipts}
        </div>
      )}

      {/* R5 完整性标记：只有明确读到权威终止（complete=true）才不提示；
          旧/部分生产端没带这个字段时按不完整处理（fail-open），不得默认全量。
          D-N5-4：原因可归因为「部分消息超响应预算未载入」时如实换用超限标注，
          不与其它部分原因混同；两种取值下都不推断被跳过的数量或内容。 */}
      {view !== null && (messageNotice ? !messageBodyVisible : view.complete !== true) && (
        <p
          data-testid="native-partial-history"
          role="note"
          className="mb-2 rounded-lg border border-[var(--status-warn)]/40 bg-[var(--status-warn)]/10 px-2 py-1.5 text-xs text-[var(--status-warn)]"
        >
          {messageNotice ??
            (view.partialReason === "OC_RESPONSE_TOO_LARGE"
              ? i18n.t("mobile.openCodeNative.messages.partialOversize")
              : i18n.t("mobile.openCodeNative.messages.partialHistory"))}
          {staleEmpty && messageRetry}
        </p>
      )}

      {/* 读取失败：保留已有视图（部分投影不因一次失败变空） */}
      {error !== null && (
        <div data-testid="native-load-error" className={RECEIPT_ERR}>
          <p>{errorCopy(error)}</p>
          <button
            type="button"
            data-testid="native-retry"
            onClick={refresh}
            className={SMALL_BUTTON}
          >
            {i18n.t("mobile.openCodeNative.retry")}
          </button>
          {/* 恢复读失败（含普通 500）保留显式重选入口：用户契约是「恢复不成功时
              仍有路可走」。但**当前平台/模式不支持重选**时不得显示一个当前平台
              做不到的操作（Windows 只读模式只开放「重读」与「返回看板」）。 */}
          {reselectSupported && (
            <button
              type="button"
              data-testid="native-reselect"
              className={SMALL_BUTTON}
              disabled={reselecting}
              onClick={() => void chooseCurrentTarget()}
            >
              {i18n.t("mobile.openCodeNative.reselect")}
            </button>
          )}
          {reselectError && <p role="status">{i18n.t("mobile.openCodeNative.reselectFailed")}</p>}
          {reselectSuperseded && (
            <p role="status" data-testid="native-reselect-superseded">
              {i18n.t("mobile.openCodeNative.reselectSuperseded")}
            </p>
          )}
          {reselectUnconfirmed && (
            <p role="status" data-testid="native-reselect-unconfirmed">
              {i18n.t("mobile.openCodeNative.reselectUnconfirmed")}{" "}
              <button
                type="button"
                className="underline"
                onClick={() => {
                  const context = lastCandidateRef.current;
                  if (context) void recoverReselect(context);
                }}
              >
                {i18n.t("mobile.openCodeNative.reselectCheckRequest")}
              </button>
            </p>
          )}
          {reselectNotCommitted && (
            <p role="status" data-testid="native-reselect-not-committed">
              {i18n.t("mobile.openCodeNative.reselectNotCommitted")}
            </p>
          )}
        </div>
      )}
      {view === null && error === null && (
        <p data-testid="native-loading" className="mb-2 text-xs text-[var(--mut)]">
          {i18n.t("mobile.openCodeNative.loading")}
        </p>
      )}

      {retryCleanup && (
        <div role="status" className="mb-2 text-xs text-[var(--mut)]">
          {i18n.t("mobile.openCodeNative.unresolvedActions.cleanupFailed")}{" "}
          <button
            type="button"
            className={SMALL_BUTTON}
            data-testid="oc-anchor-cleanup"
            onClick={retryCleanup}
          >
            {i18n.t("mobile.openCodeNative.unresolvedActions.cleanupRetry")}
          </button>
        </div>
      )}
      {archiveBlocked && archiveEntry}
      {/* 暂停状态由 OpenCodeNativeQueue 的 onPausedChange 上报，在输入区展示。
          队列区块本身只在「需要处理」时出现（待发/未决/读取失败）。 */}
      {/* 仅按本人原控制 ID 恢复不依赖 outbox 读取准入。无读权时不传绑定，不读队列。 */}
      <OpenCodeNativeQueue
        beginActionConnectivity={beginActionConnectivity}
        key={bindingScope}
        sessionId={sessionId}
        windowIdentity={windowIdentity}
        concludedActionIds={concludedActionIds.current}
        onControlAnchorChange={setActiveControl}
        capabilityRevision={view?.capabilityRevision ?? undefined}
        objectRevision={view?.objectRevision ?? undefined}
        runtimeState={view?.runtimeState}
        initialModeOnly={view?.initialModeOnly}
        previousDispatch={previousDispatch}
        dispatchRefreshPending={dispatchRefreshPending}
        dispatchView={(previousDispatch && view) || undefined}
        onPreviousDispatchRefresh={refreshPreviousDispatch}
        operationDecisions={view?.operationDecisions}
        readBindingToken={view?.readCapabilities?.readOutbox === true ? readBinding : null}
        confirmUnknownAllowed={confirmUnknownAllowed}
        bindingToken={
          view?.readCapabilities?.readOutbox === true &&
          !windowWriteBlocked &&
          owned &&
          bindingBound &&
          view?.sessionId === sessionId
            ? view.bindingToken
            : null
        }
        refreshKey={`${receipt?.kind ?? ""}:${sending}:${archiveRefresh}`}
        writeBlockedCode={viewWriteBlockedCode}
        readFailed={readFailed || bindingRefused}
        previewUnavailable={windowWriteBlocked}
        onBindingRefusal={recordBindingRefusal}
        onPausedChange={(paused) => setOutboxPaused(paused)}
        onOutboxControlChange={setOutboxControl}
        onReviewed={(action) => {
          if (readAnchor(sessionId, windowIdentity) === action.actionId && !sendingRef.current) {
            sendEpochRef.current += 1;
            settle(action.actionId, action, null);
            setVerifyFailed(false);
            setVerifyMissing(false);
            setVerifyErrorCode(null);
          }
          removeConcludedAnchor(sessionId, action.actionId);
          refresh();
        }}
        onEditDraft={makeLocalDraftCommit}
        hasLocalDraft={draft.trim() !== "" || attachments.length > 0}
        onPrepareLegacyDraft={() => {
          const revisionAtRequest = draftRevision.current;
          const originalAttachments = attachmentSnapshot.current;
          return (actionId, draftText) => {
            removeConcludedAnchor(sessionId, actionId);
            setAnchorChecks((prev) => {
              const next = { ...prev };
              delete next[actionId];
              return next;
            });
            if (
              draftRevision.current !== revisionAtRequest ||
              attachmentSnapshot.current !== originalAttachments
            ) {
              setReEditNotice(i18n.t("mobile.openCodeNative.outbox.legacyWithdrawDraftConflict"));
            } else {
              draftRevision.current += 1;
              setDraft(draftText);
              nativeInputRef.current?.focus();
            }
            refresh();
          };
        }}
        onLegacyActionResolved={(actionId) => {
          removeConcludedAnchor(sessionId, actionId);
          setAnchorChecks((prev) => {
            const next = { ...prev };
            delete next[actionId];
            return next;
          });
          refresh();
        }}
      />

      {/* 未收敛（锚在场）：**唯一**的出口块。发送在途时不显示（避免把当前动作
          误读成「上次」），发送一落地、锚仍在就立刻出现——包括核对失败之后 */}
      {unresolved && !sending && unresolvedActionId !== null && (
        <div data-testid={unresolvedTestId} className={RECEIPT_NEUTRAL}>
          <p>{unresolvedTitle}</p>
          {unresolvedDetail !== null && (
            <p data-testid="native-unresolved-detail" className="mt-0.5 text-[var(--mut)]">
              {unresolvedDetail}
            </p>
          )}
          <UnresolvedActions
            verifying={verifying}
            verifyTestId={unresolvedVerifyTestId}
            onVerify={() => void handleVerify(unresolvedActionId)}
            onAbandon={handleAbandon}
          />
          {abandonFailed === unresolvedActionId && (
            <p role="status" data-testid="native-abandon-error">
              {i18n.t("mobile.openCodeNative.unresolvedActions.abandonFailed")}
            </p>
          )}
          {/* patch3 D2：确认终态未知并解锁重选（文案如实：结果最终未知；后端对仍可
              核对的活代际行 fail-closed 拒绝，拒绝原因挂在下方短注）。 */}
          {confirmUnknownAllowed && (
            <div className="mt-1">
              <button
                type="button"
                data-testid="native-confirm-unknown"
                disabled={confirmUnknownBusy !== null}
                onClick={() => handleConfirmUnknownSend(unresolvedActionId)}
                className={SMALL_BUTTON}
              >
                {confirmUnknownBusy === unresolvedActionId
                  ? i18n.t("mobile.openCodeNative.confirmUnknownBusy")
                  : i18n.t("mobile.openCodeNative.confirmUnknown")}
              </button>
              {confirmUnknownError?.actionId === unresolvedActionId && (
                <p data-testid="native-confirm-unknown-error" role="status" className="mt-0.5">
                  {confirmUnknownError.text}
                </p>
              )}
            </div>
          )}
        </div>
      )}

      {/* T7 范围（用户 2026-11-03 裁决）：只读原始 Ruleset，不提供权限档切换。
          这里明确“原始规则”，不冒充合并后的最终有效权限。 */}
      {owned &&
        view !== null &&
        (view.permissionRulesKnown === false || (view.permissionRules?.length ?? 0) > 0) && (
          <section
            data-testid="native-permission-rules"
            className="mb-2 rounded-lg bg-[var(--cb)] px-2 py-1 text-xs"
          >
            <h3 className="font-medium text-[var(--tx)]">
              {i18n.t("mobile.openCodeNative.permissionRules.title")}
            </h3>
            <p className="mt-0.5 text-[var(--mut)]">
              {i18n.t("mobile.openCodeNative.permissionRules.readOnly")}
            </p>
            {view.permissionRulesKnown === false ? (
              <p
                data-testid="native-permission-rules-unknown"
                className="mt-0.5 text-[var(--status-warn)]"
              >
                {i18n.t("mobile.openCodeNative.permissionRules.unknown")}
              </p>
            ) : (
              <ul className="mt-0.5 space-y-0.5">
                {(view.permissionRules ?? []).map((rule, index) => (
                  <li
                    key={`${rule.action}-${rule.resource}-${index}`}
                    className="text-[var(--mut)]"
                  >
                    {rule.action} {rule.resource} → {rule.effect}
                  </li>
                ))}
              </ul>
            )}
          </section>
        )}

      {actionListErrorSession === sessionId && (
        <p role="status" data-testid="native-action-list-error" className="mb-2 text-xs">
          {i18n.t("mobile.openCodeNative.actionListReadFailed")}{" "}
          <button type="button" className="underline" onClick={() => syncActionAnchors()}>
            {i18n.t("mobile.openCodeNative.actionListRetry")}
          </button>
        </p>
      )}

      {/* 已受理（N4）不再常驻成列表（R3-slim）：已证受理属正常流转，消息进入原生记录
          后只在正文出现一次。`acknowledgedSends` 派生仍保留——它继续参与死代际重选入口
          的在场判定（不在本区渲染），只读核对入口由「未确认动作」的 send 锚承担。 */}
      {/* 「核对结果」的一次性反馈：本次核对已收敛（自动淡出/可关闭，不常驻，
          也不是任何重发或账本改写）。 */}
      {anchorVerifyNotice !== null && (
        <p
          role="status"
          data-testid="native-action-verify-success"
          className="mb-2 flex flex-wrap items-center gap-2 rounded-lg bg-[var(--status-good)]/10 px-3 py-2 text-xs text-[var(--status-good)]"
        >
          <span>{anchorVerifyNotice.text}</span>
          <button
            type="button"
            data-testid="native-action-verify-success-dismiss"
            className="underline"
            onClick={() => setAnchorVerifyNotice(null)}
          >
            {i18n.t("mobile.openCodeNative.unresolvedActions.dismissCheck")}
          </button>
        </p>
      )}
      {/* 未确认动作（G3）：answer/decide 的恢复锚。**不依赖** `view.pending` 与问答卡
          生命周期——卡片卸载、pending 消失、页面刷新后，这里仍是唯一的只读核对入口。
          没有重发按钮：核对只走 `verifyOpenCodeActionWithTimeout`（15s 超时，只读）。 */}
      {unresolvedAnchorRows.length > 0 && (
        <section data-testid="native-unresolved-actions" className="mb-2 space-y-1">
          <div className="flex items-center justify-between gap-2">
            <h3 className="text-xs font-medium text-[var(--tx)]">
              {i18n.t("mobile.openCodeNative.unresolvedActions.title")}
            </h3>
            <button
              type="button"
              data-testid="native-action-dismiss-all"
              className={SMALL_BUTTON}
              onClick={() =>
                setDismissedAnchorChecks((prev) => {
                  const next = new Set(prev);
                  for (const item of unresolvedAnchorRows) next.add(item.actionId);
                  return next;
                })
              }
            >
              {i18n.t("mobile.openCodeNative.unresolvedActions.dismissAll")}
            </button>
          </div>
          {unresolvedAnchorRows.map((item) => {
            const note = dismissedAnchorChecks.has(item.actionId)
              ? undefined
              : anchorChecks[item.actionId];
            const decisionNote = decisionNotes[item.targetId];
            const decisionAccepted =
              item.kind === "decide" &&
              (item.ledger?.state === "acknowledged" ||
                (decisionNote?.kind === "unknown" &&
                  decisionNote.actionId === item.actionId &&
                  decisionNote.accepted));
            const matched = located?.get(item.actionId);
            const original = matched && view?.inbox.find((entry) => entry.id === matched.itemId);
            const targetedReview =
              (original && matched ? reviewInboxRetract(original, matched) : null) ??
              protectedReview(item.actionId);
            const busy = originalBusy.get(item.actionId);
            const rowVerifying = busy === "verify" || anchorVerifying === item.actionId;
            const originalDispatching =
              originalWindowSource(item, windowIdentity) && item.ledger?.state === "dispatching";
            const kindLabel =
              item.operation === "prioritize_outbox"
                ? i18n.t("mobile.openCodeNative.outbox.prioritize")
                : item.operation === "rebind_outbox"
                  ? i18n.t("mobile.openCodeNative.outbox.rebind")
                  : item.operation === "promote_inbox"
                    ? i18n.t("mobile.openCodeNative.outbox.prioritizeInterrupt")
                    : item.kind === "answer"
                      ? i18n.t("mobile.openCodeNative.unresolvedActions.answer")
                      : item.kind === "decide"
                        ? i18n.t("mobile.openCodeNative.unresolvedActions.decide")
                        : item.kind === "stop"
                          ? i18n.t("mobile.openCodeNative.unresolvedActions.stop")
                          : item.kind === "retract"
                            ? i18n.t("mobile.openCodeNative.unresolvedActions.retract")
                            : item.kind === "send"
                              ? i18n.t("mobile.openCodeNative.unresolvedActions.send")
                              : i18n.t("mobile.openCodeNative.unresolvedActions.setAgent");
            return (
              <div
                key={item.actionId}
                role="group"
                aria-label={i18n.t("mobile.openCodeNative.unresolvedActions.rowLabel", {
                  kind: kindLabel,
                  targetId: item.targetId,
                })}
                data-testid="native-action-anchor"
                data-action-id={item.actionId}
                data-kind={item.kind}
                data-target-id={item.targetId}
                className="rounded-lg bg-[var(--cb)] px-2 py-1 text-xs"
              >
                <p className="text-[var(--tx)]">
                  {kindLabel}
                  {item.targetId && (
                    <>
                      {" · "}
                      {i18n.t("mobile.openCodeNative.unresolvedActions.target", {
                        targetId: item.targetId,
                      })}
                    </>
                  )}
                </p>
                {decisionAccepted && (
                  <p>{i18n.t("mobile.openCodeNative.pending.decisionAcknowledged")}</p>
                )}
                {!windowIdentity && item.windowIdentity && (
                  <p className="text-[var(--mut)]">
                    {i18n.t(
                      originalDispatching
                        ? "mobile.openCodeNative.unresolvedActions.originalDispatching"
                        : "mobile.openCodeNative.unresolvedActions.originalWindow"
                    )}
                  </p>
                )}
                {windowIdentity &&
                  !item.windowIdentity &&
                  (item.targetId !== "" || !item.operation) && (
                    <p className="text-[var(--mut)]">
                      {i18n.t("mobile.openCodeNative.unresolvedActions.unknownSource")}
                    </p>
                  )}
                {note !== undefined && (
                  <div
                    data-testid="native-action-verify-note"
                    data-note={note.kind}
                    className="mt-0.5 flex flex-wrap items-center gap-2 text-[var(--mut)]"
                  >
                    <span
                      role="status"
                      aria-live="polite"
                      data-testid={
                        note.kind === "failed"
                          ? "native-action-verify-failed"
                          : note.kind === "notFound"
                            ? "native-action-verify-not-found"
                            : "native-action-verify-unconfirmed"
                      }
                    >
                      {anchorCheckCopy(note)}
                    </span>
                    <button
                      type="button"
                      data-testid="native-action-verify-dismiss"
                      data-action-id={item.actionId}
                      onClick={() =>
                        setDismissedAnchorChecks((prev) => {
                          const next = new Set(prev);
                          next.add(item.actionId);
                          return next;
                        })
                      }
                      className="underline"
                    >
                      {i18n.t("mobile.openCodeNative.unresolvedActions.dismissCheck")}
                    </button>
                  </div>
                )}
                {/* 2026-11-22 现场：模式切换**在途**（`dispatching`，通常 1–2 秒）也被写成
                    「操作结果尚未确认」，看起来像失败。在途只说明「还没回来」，不是「可能没生效」：
                    这一类改为「切换中」，不挂「未确认」措辞，也不催用户去核对。
                    只有真正没有结论（unconfirmed/无账本）时才保留原措辞。 */}
                {item.kind === "set_agent" &&
                  !originalDispatching &&
                  (item.ledger?.state === "dispatching" || item.ledger?.state === "queued") && (
                    <p data-testid="native-action-inflight" className="mt-0.5 text-[var(--mut)]">
                      {i18n.t("mobile.openCodeNative.unresolvedActions.inFlight", {
                        kind: i18n.t("mobile.openCodeNative.unresolvedActions.setAgent"),
                      })}
                    </p>
                  )}
                {!originalWindowSource(item, windowIdentity) &&
                  (item.kind === "answer" ||
                    item.kind === "decide" ||
                    (item.kind === "stop" && stopReceipt?.kind !== "unknown") ||
                    (item.kind === "set_agent" &&
                      item.ledger?.state !== "dispatching" &&
                      item.ledger?.state !== "queued")) && (
                    <p
                      data-testid="native-action-unknown-disposition"
                      className="mt-0.5 text-[var(--mut)]"
                    >
                      {i18n.t(
                        item.kind === "answer" || item.kind === "decide"
                          ? "mobile.openCodeNative.unresolvedActions.pendingDisposition"
                          : allowLegacy
                            ? "mobile.openCodeNative.unresolvedActions.unknownDisposition"
                            : "mobile.openCodeNative.unresolvedActions.unknownDispositionNative"
                      )}
                    </p>
                  )}
                {targetedReview ?? (
                  <>
                    <button
                      type="button"
                      data-testid="native-action-verify"
                      data-action-id={item.actionId}
                      disabled={!!busy || rowVerifying}
                      onClick={() => void handleAnchorVerify(item)}
                      className={SMALL_BUTTON}
                    >
                      {rowVerifying
                        ? i18n.t("mobile.openCodeNative.unresolvedActions.verifying")
                        : i18n.t("mobile.openCodeNative.unresolvedActions.verify")}
                    </button>
                    {item.ledger?.state !== "dispatching" && (
                      <button
                        type="button"
                        data-testid="native-action-abandon"
                        data-action-id={item.actionId}
                        disabled={!!busy || abandonAnchorBusy === item.actionId}
                        onClick={() => void handleAbandonAnchorRow(item)}
                        className={`${SMALL_BUTTON} ml-2`}
                      >
                        {busy === "abandon" || abandonAnchorBusy === item.actionId
                          ? i18n.t("mobile.openCodeNative.unresolvedActions.abandoning")
                          : i18n.t("mobile.openCodeNative.unresolvedActions.abandon")}
                      </button>
                    )}
                    {abandonAnchorError?.actionId === item.actionId && (
                      <p data-testid="native-action-abandon-error" role="status" className="mt-0.5">
                        {abandonAnchorError.text}
                      </p>
                    )}
                    {renderUnknownConfirmation(item)}
                  </>
                )}
              </div>
            );
          })}
        </section>
      )}

      {/* 待处理列表读取失败：如实说明「暂不可用 / 待重试」。
          绝不渲染成「没有待处理」，也不显示成已处理/已取消——正文与工具结果
          此时仍然可信并照常展示（Task 1 分级降级）。 */}
      {view !== null &&
        (view.formsUnavailable || view.permissionsUnavailable || view.pendingUnavailable) && (
          <section
            data-testid="native-pending-unavailable"
            className="mb-2 rounded border border-[var(--bd)] p-2"
          >
            <h3 className="text-xs font-medium text-[var(--tx)]">
              {i18n.t("mobile.openCodeNative.pending.unavailableTitle")}
            </h3>
            {view.formsUnavailable && (
              <p role="status">
                {i18n.t("mobile.openCodeNative.pending.formsUnavailable", {
                  code: view.formsUnavailable,
                })}
              </p>
            )}
            {view.permissionsUnavailable && (
              <p role="status">
                {i18n.t("mobile.openCodeNative.pending.permissionsUnavailable", {
                  code: view.permissionsUnavailable,
                })}
              </p>
            )}
            {!view.formsUnavailable && !view.permissionsUnavailable && (
              <p role="status">
                {i18n.t("mobile.openCodeNative.pending.unavailableHint", {
                  code: view.pendingUnavailable,
                })}
              </p>
            )}
          </section>
        )}

      {/* 待处理：表单挂可写卡（能力放行时）；审批点击决定即确认（先发 once/always/reject
          中后端列出且能力已放行的词；红卡视觉与 ApproveCard 一致） */}
      {view !== null && pendingRows.length > 0 && (
        <section data-testid="native-pending" className="mb-2 space-y-1">
          <h3 className="text-xs font-medium text-[var(--tx)]">
            {i18n.t("mobile.openCodeNative.pending.title")}
          </h3>
          {pendingRows.map((p) =>
            p.kind === "form" ? (
              answerCardMounted || view.formsUnavailable ? (
                <div
                  key={`form-${formScope}-${p.id}`}
                  className="space-y-1"
                  hidden={Boolean(view.formsUnavailable)}
                >
                  {/* 绑定阻断：一句连接指针（原因只在绑定门），卡保持挂载、只锁写 */}
                  {!bindingBound && !readOnlyNative && (
                    <p data-testid="native-pending-form-binding" className="text-[var(--mut)]">
                      {i18n.t("mobile.openCodeNative.pending.formBindingBlocked")}
                    </p>
                  )}
                  <OpenCodeQuestionGroupCard
                    beginActionConnectivity={beginActionConnectivity}
                    sessionId={sessionId}
                    bindingToken={view.bindingToken}
                    windowIdentity={windowIdentity}
                    capabilityRevision={view.capabilityRevision ?? undefined}
                    form={p}
                    suspended={Boolean(view.formsUnavailable)}
                    writeBlocked={
                      !writeGateOpen ||
                      !answerAllowed ||
                      Boolean(view.formsUnavailable) ||
                      !!pendingBlockers.get(p)
                    }
                    onChanged={refresh}
                    onFormSettled={handleFormSettled}
                    concludedActionIds={concludedActionIds.current}
                  />
                </div>
              ) : (
                <PendingFormRow
                  key={`form-${p.id}`}
                  item={p}
                  blockedReason={
                    view.operationDecisions?.answer_group?.reasonCode ??
                    view.capabilities.answer_group?.reasonCode ??
                    null
                  }
                />
              )
            ) : (
              <PendingPermissionRow
                key={`permission-${p.id}`}
                item={p}
                allowedDecisions={
                  owned && writeGateOpen && !view.permissionsUnavailable && !pendingBlockers.get(p)
                    ? DECISION_WORDS.filter(
                        (word) =>
                          p.decisions.includes(word) &&
                          (word !== "always" || canSavePermission(view, p)) &&
                          operationState(
                            view.operationDecisions?.[decisionCapability(word)],
                            true,
                            true
                          ) === "enabled"
                      )
                    : []
                }
                disabledDecisions={
                  owned &&
                  !readFailed &&
                  !bindingRequired &&
                  (!writeGateOpen || view.permissionsUnavailable || !!pendingBlockers.get(p))
                    ? DECISION_WORDS.filter(
                        (word) =>
                          p.decisions.includes(word) &&
                          (word !== "always" || canSavePermission(view, p)) &&
                          view.operationDecisions?.[decisionCapability(word)]?.compatibility ===
                            "supported"
                      )
                    : []
                }
                bindingBlocked={!bindingBound && !readOnlyNative}
                readBlocked={
                  readFailed || windowWriteBlocked || bindingRequired || !!pendingBlockers.get(p)
                }
                deciding={deciding[p.id] ?? null}
                verifying={decisionVerifying === p.id}
                note={visibleDecisionNote(decisionNotes[p.id], concludedActionIds.current)}
                onDecide={(word) => void handleDecide(p, word)}
                onVerify={handleDecisionVerify}
              />
            )
          )}
        </section>
      )}

      {/* 原生 inbox（排队/插队的待消费项）：**默认展开**为单行队列项（2026-12-08
          用户口径）；queue / steer 文案必须区分（一个是排队，一个是打断）。 */}
      {view !== null && view.inbox.length > 0 && (
        <section data-testid="native-inbox" className="mb-2 space-y-1">
          <button
            type="button"
            data-testid="native-inbox-toggle"
            aria-expanded={inboxOpen}
            onClick={() => setInboxOpen((value) => !value)}
            className={SMALL_BUTTON}
          >
            {i18n.t("mobile.openCodeNative.inbox.toggle", { count: view.inbox.length })}
          </button>
          {inboxOpen && (
            <div className="space-y-1">
              {view.inbox.map((item, index) => (
                <InboxRow
                  key={item.id}
                  previewScope={bindingScope}
                  previewRevision={view.revision}
                  previewUnavailable={
                    readFailed || bindingRefused || windowWriteBlocked || !readBinding
                  }
                  item={item}
                  position={index + 1}
                  canPromote={
                    SHOW_OPENCODE_STEER_CONTROLS &&
                    operationState(
                      view.operationDecisions?.promote_inbox,
                      item.delivery === "queue",
                      owned && writeGateOpen
                    ) === "enabled"
                  }
                  showPromote={
                    SHOW_OPENCODE_STEER_CONTROLS &&
                    operationState(
                      view.operationDecisions?.promote_inbox,
                      item.delivery === "queue",
                      owned && writeGateOpen
                    ) !== "hidden"
                  }
                  review={reviewInboxRetract(item)}
                  retractBlockedReason={inboxBlock(item)}
                  retracting={retractingId === item.id}
                  note={
                    retractNotes[item.id]?.revision === item.objectRevision
                      ? (retractNotes[item.id]?.kind ?? null)
                      : null
                  }
                  onRetract={() => void handleInboxRetract(item, false)}
                  onPromote={() => void handlePromote(item.id, item.objectRevision)}
                  onReEdit={() => void handleInboxRetract(item, true)}
                />
              ))}
            </div>
          )}
        </section>
      )}

      {/* 详情页使用同一正文区域；独立输入面板保留可展开窗口。 */}
      {view !== null && (
        <ConversationLocation target={conversationTarget} visible={showConversation}>
          <section data-testid="native-messages" className="mb-2">
            {!conversationTarget && (
              <button
                type="button"
                data-testid="native-messages-toggle"
                onClick={() => setShowMessages((v) => !v)}
                className={SMALL_BUTTON}
              >
                {showMessages
                  ? i18n.t("mobile.openCodeNative.messages.hide")
                  : messageNotice
                    ? i18n.t("mobile.openCodeNative.messages.showPartial")
                    : i18n.t("mobile.openCodeNative.messages.show", {
                        count: view.messages.length,
                      })}
              </button>
            )}
            {messageBodyVisible && (
              <div className="mt-1 rounded-xl bg-[var(--cd)] px-2 py-2">
                {(messageNotice || !view.complete) && (
                  <p
                    data-testid="native-messages-partial"
                    role="note"
                    className="mb-1 text-xs text-[var(--mut)]"
                  >
                    {messageNotice ?? i18n.t("mobile.openCodeNative.messages.partial")}
                    {staleEmpty && messageRetry}
                  </p>
                )}
                {view.messages.length === 0 ? (
                  !messageNotice && (
                    <p className="text-xs text-[var(--mut)]">
                      {i18n.t("mobile.openCodeNative.messages.empty")}
                    </p>
                  )
                ) : (
                  <ul className="space-y-1">
                    {view.messages.map((m) => {
                      // 关联键 = 原生 `messageID + callID`（官方 metadata 同形），不是投影 seq：
                      // 不要把非数字 id 强转成 Number（会得到 NaN，结果永远挂不上）。
                      const anchorId = view.messageIds?.[String(m.seq)];
                      const anchorCall = view.toolCallIds?.[String(m.seq)];
                      return (
                        <NativeMessageRow
                          key={m.seq}
                          message={m}
                          nativeId={anchorId}
                          renderBody={
                            !fileReadBlocked && detachedContext.fileBody?.view === view
                              ? detachedContext.fileBody.render
                              : renderBody
                          }
                          processFold={processFold}
                          files={view.files?.[String(m.seq)] ?? []}
                          // P3-4b：逐窗（windowIdentity 在场）也恢复预览入口——
                          // 预览读取携带同一 windowIdentity，绝不回落默认 SQLite 串库。
                          onPreview={
                            fileReadBlocked || detachedContext.fileRejected
                              ? undefined
                              : (name, path) =>
                                  setAttachmentPreview({ name, path, owner: attachmentOwner })
                          }
                          questionResults={
                            m.kind === "tool-call" &&
                            m.toolName === "question" &&
                            anchorId &&
                            anchorCall
                              ? (questionResultsBySeq.get(`${anchorId}:${anchorCall}`) ?? [])
                              : []
                          }
                        />
                      );
                    })}
                  </ul>
                )}
              </div>
            )}
          </section>
        </ConversationLocation>
      )}

      {/* 回执槽（发送结论；与 inbox/待处理的读回结论分列） */}
      {receiptNode}

      {/* G4 patch7（GC）：已接管详情错误区「重新选择当前目标」入口。绑定死亡/核对受阻
          形态在场才渲染（判据见 ownedReselectEntry）；点击走既有 preview→route/native
          版本 CAS 链（复用 chooseCurrentTarget，routeVersion 缺省态兼容），成功后绑定
          重建、面板回 owned、零重投。 */}
      {ownedReselectEntry && (
        <div
          data-testid="native-reselect-owned"
          className="mb-2 rounded-lg border border-[var(--status-warn)]/40 bg-[var(--status-warn)]/10 px-2 py-1.5 text-xs"
        >
          <p className="text-[var(--status-warn)]">
            {i18n.t("mobile.openCodeNative.reselectOwnedHint")}
          </p>
          <button
            type="button"
            data-testid="native-reselect-owned-button"
            className={`${SMALL_BUTTON} mt-1`}
            disabled={reselecting}
            onClick={() => void chooseCurrentTarget()}
          >
            {i18n.t("mobile.openCodeNative.reselect")}
          </button>
          {reselectError && <p role="status">{i18n.t("mobile.openCodeNative.reselectFailed")}</p>}
          {reselectSuperseded && (
            <p role="status" data-testid="native-reselect-superseded">
              {i18n.t("mobile.openCodeNative.reselectSuperseded")}
            </p>
          )}
          {reselectUnconfirmed && (
            <p role="status" data-testid="native-reselect-owned-unconfirmed">
              {i18n.t("mobile.openCodeNative.reselectUnconfirmed")}{" "}
              <button
                type="button"
                className="underline"
                onClick={() => {
                  const context = lastCandidateRef.current;
                  if (context) void recoverReselect(context);
                }}
              >
                {i18n.t("mobile.openCodeNative.reselectCheckRequest")}
              </button>
            </p>
          )}
        </div>
      )}

      {/* R3 会话级阻断门：连接问题**只在这一处**解释（具体原因 + 一个可执行入口），
          就近挂在受影响的输入区上方；恢复（desktopBound）后整块消失，
          草稿、未确认锚与正式结果都不受影响。
          R3 复审 F2：重连命令全文/复制不在门里——门上的唯一入口直接打开连接详情，
          命令全文、复制与「重新检测」都集中在这份按需展开的详情里。 */}
      {bindingGateVisible && (
        <section
          data-testid="native-binding-gate"
          className="mb-2 rounded-lg border border-[var(--status-warn)]/40 bg-[var(--status-warn)]/10 px-2 py-1.5 text-xs"
        >
          {/* I1：门上的原因与下一步必须与实际原因相符——身份拒绝给身份文案 +
                重新读取（每次只读投影都会重跑身份核验）；桌面未连接才给重连指引。 */}
          <p className="text-[var(--status-warn)]">
            {identityRefused
              ? i18n.t("mobile.openCodeNative.route.bindingGateIdentityRefused")
              : i18n.t("mobile.openCodeNative.route.bindingGate")}
          </p>
          {identityRefused ? (
            <button
              type="button"
              data-testid="native-binding-recheck"
              className={SMALL_BUTTON}
              onClick={() => refresh()}
            >
              {i18n.t("mobile.openCodeNative.retry")}
            </button>
          ) : (
            <button
              type="button"
              data-testid="native-binding-details"
              className={SMALL_BUTTON}
              onClick={() => setConnectionDetailsOpen(true)}
            >
              {i18n.t("mobile.openCodeNative.route.bindingDetails")}
            </button>
          )}
        </section>
      )}

      {/* 原生输入区：上传中禁发；正文为空禁发（仅附件消息本批不放行） */}
      {attachments.length > 0 && (
        <div data-testid="native-attachments" className="mb-1 flex flex-wrap gap-1">
          {attachments.map((a) => (
            <span
              key={a.id}
              data-testid="native-attachment"
              data-status={a.status}
              className="rounded-full bg-[var(--cb)] px-2 py-0.5 text-xs text-[var(--tx)]"
            >
              {a.name}
              {a.status === "uploading" ? " …" : ""}
              {a.status === "ready" && a.excludeWarning ? (
                <span
                  data-testid="native-attachment-exclude-warning"
                  className="ml-1 text-[var(--status-warn)]"
                >
                  {i18n.t("mobile.openCodeNative.composer.excludeWarning")}
                </span>
              ) : null}
              {a.status === "failed" ? (
                <span
                  data-testid="native-attachment-error"
                  data-error-code={a.errorCode ?? "upload_failed"}
                  className="ml-1 text-[var(--mut)]"
                >
                  {a.errorCode === "upload_gate_refused" && a.refusalCode
                    ? i18n.t(
                        nativeErrorKey(a.refusalCode) ??
                          "mobile.openCodeNative.composer.attachmentUploadFailed"
                      )
                    : i18n.t(attachmentErrorKey(a.errorCode ?? "upload_failed"))}
                </span>
              ) : null}
              <button
                type="button"
                data-testid="native-attachment-remove"
                onClick={() => {
                  attachmentControllers.current.get(a.id)?.abort();
                  attachmentControllers.current.delete(a.id);
                  attachmentBudget.current.delete(a.id);
                  setAttachments((prev) => prev.filter((x) => x.id !== a.id));
                }}
                className="ml-1 text-[var(--mut)]"
              >
                ×
              </button>
            </span>
          ))}
        </div>
      )}
      {uploading && (
        <p data-testid="native-upload-gating" className="mb-1 text-xs text-[var(--mut)]">
          {i18n.t("mobile.openCodeNative.composer.uploadGating")}
        </p>
      )}
      {/* 失败附件 = 发送键被禁用：说明「为什么点不了」，出口是移除/重选（不新增二次确认） */}
      {reEditNotice !== null && (
        <p
          role="status"
          data-testid="native-reedit-notice"
          className="mb-1 flex flex-wrap items-center gap-2 rounded-lg bg-[var(--cb)] px-2 py-1.5 text-xs text-[var(--tx)]"
        >
          <span>{typeof reEditNotice === "string" ? reEditNotice : reEditNotice.text}</span>
          <button type="button" className="underline" onClick={() => setReEditNotice(null)}>
            {i18n.t("mobile.openCodeNative.unresolvedActions.dismissCheck")}
          </button>
        </p>
      )}
      {uploadFailed && (
        <p
          data-testid="native-upload-failed-gating"
          role="note"
          className="mb-1 text-xs text-[var(--status-danger)]"
        >
          {i18n.t("mobile.openCodeNative.composer.uploadFailedGating")}
        </p>
      )}
      {!sendAllowed &&
        view !== null &&
        (sendDecision ? !sendDecision.allowed : view.capabilities.send?.allowed !== true) &&
        !sendBlockedDuplicatedByGate &&
        // 整表归属门在场时由门统一解释；公共归属已证但仅 Send 被拒时
        // （bindingRequired=false + routeReasonCode 仍带旧原因码）必须显示
        // Send 自己的逐操作原因，不能被 routeReasonCode 抑制。
        !identityRefused && (
          <p data-testid="native-send-blocked" className={RECEIPT_ERR}>
            {sendBlockedCopy}
          </p>
        )}
      {/* 未收敛的锚在场：发送键锁住（草稿仍可编辑），出口只有核对/放弃。
          R3-slim：**同一动作只允许一处说明**——未收敛块已在渲染（它自己描述了「结果未确认」
          并给出核对/放弃出口）时，这里不再重复一遍锁定文案；只有未收敛块没在场
          （发送在途等）才用这句解释为什么发送键不可用。 */}
      {unresolved && !sending && unresolvedActionId === null && (
        <p data-testid="native-send-locked" className={RECEIPT_NEUTRAL}>
          {i18n.t("mobile.openCodeNative.composer.lockedByUnresolved")}
        </p>
      )}
      {previousDispatch && (
        <p
          role="status"
          data-testid="previous-dispatch"
          className="mb-1 text-xs break-words text-[var(--status-warn)]"
        >
          {previousDispatch.notice}{" "}
          {previousFifoBlocked && <span>{i18n.t("mobile.openCodeNative.previous.fifo")} </span>}
          <button type="button" className="underline" onClick={refreshPreviousDispatch}>
            {i18n.t("mobile.openCodeNative.previous.refresh")}
          </button>
        </p>
      )}
      {view?.previousDispatchReason === "previous_dispatch_unverified" &&
        view.sessionId === sessionId &&
        readActionListAllowed &&
        view.readCapabilities?.verifyAction === true &&
        !windowWriteBlocked &&
        !readFailed &&
        !bindingRefused &&
        !!readBinding &&
        !!frozenHostId &&
        currentConfirmedHostId() === frozenHostId &&
        viewPairingEpoch === pairingEpoch && (
          <OpenCodeDeviceReview
            key={JSON.stringify([
              inboxScope,
              runtimeIdentityKey,
              frozenHostId,
              windowReadEpoch,
              represented,
            ])}
            sessionId={sessionId}
            hostId={frozenHostId}
            epoch={pairingEpoch}
            represented={represented}
            refresh={refreshPreviousDispatch}
          />
        )}
      {outboxPaused && (
        <p role="status" className="mb-1 text-xs text-[var(--mut)]">
          {i18n.t("mobile.openCodeNative.composer.pausedShort")}
        </p>
      )}
      <textarea
        ref={nativeInputRef}
        data-testid="native-input"
        value={draft}
        onChange={(e) => {
          draftRevision.current += 1;
          setDraft(e.target.value);
        }}
        rows={2}
        maxLength={10000}
        placeholder={i18n.t("mobile.openCodeNative.composer.placeholder")}
        className="composer-text block max-h-40 min-h-9 w-full resize-none rounded-2xl bg-[var(--cb)] px-3 py-1.5 text-sm text-[var(--tx)] outline-none"
      />
      <div className="composer-toolrow">
        {attachmentsState !== "hidden" && (
          <>
            <button
              type="button"
              data-testid="native-attach"
              aria-label={i18n.t("mobile.openCodeNative.composer.attach")}
              disabled={!attachmentEntryAllowed}
              onClick={() => fileInputRef.current?.click()}
              className="ui-button composer-attachment-button"
            >
              <Plus size={20} />
            </button>
            <input
              key={JSON.stringify([bindingScope, attachmentEntryAllowed])}
              ref={fileInputRef}
              data-testid="native-file-input"
              disabled={!attachmentEntryAllowed}
              type="file"
              accept={sharedSession ? "text/plain,image/png" : undefined}
              multiple
              hidden
              onChange={(e) => {
                const files = Array.from(e.target.files ?? []);
                e.target.value = "";
                if (files.length > 0) addFiles(files);
              }}
            />
          </>
        )}
        {(currentMode !== null || queueControl) && (
          <button
            type="button"
            className="composer-summary"
            data-testid="native-session-options-trigger"
            aria-haspopup="dialog"
            aria-label={i18n.t("mobile.sessionOptions.summaryAria", {
              summary: currentMode !== null ? modeSummary : i18n.t("mobile.sessionOptions.title"),
            })}
            onClick={() => {
              modeDialog.current?.showModal();
              setModeOpen(true);
            }}
          >
            <SlidersHorizontal size={15} aria-hidden="true" />
            <span>
              {currentMode !== null ? (
                <>
                  <span data-testid="native-mode-current">{modeLabel}</span>
                  {modelSummary && ` · ${modelSummary}`}
                </>
              ) : (
                <span>{i18n.t("mobile.sessionOptions.title")}</span>
              )}
            </span>
            <ChevronDown size={15} aria-hidden="true" />
          </button>
        )}
        {stopInlineVisible ? (
          <ComposerPrimaryAction
            key="stop"
            testId="native-stop"
            action={{ kind: "stop", enabled: sending || (stopAvailable && !stopping) }}
            stopBusy={stopping}
            paused={outboxPaused}
            sendLabel={i18n.t(
              outboxPaused
                ? "mobile.openCodeNative.composer.holdDraft"
                : "mobile.openCodeNative.composer.send"
            )}
            reasonText={
              stopAvailable || sending || stopping
                ? i18n.t("mobile.openCodeNative.composer.stopInline")
                : i18n.t("mobile.openCodeNative.composer.stopBlocked")
            }
            onSend={() => void handleSend("queue")}
            onStop={handleInlineStop}
          />
        ) : sendState === "hidden" ||
          (view?.runtimeState === "running" && !hasDraft && stopState === "hidden") ? null : (
          <ComposerPrimaryAction
            key="send"
            testId="native-send"
            action={{ kind: "send", enabled: canSend }}
            stopBusy={stopping}
            paused={outboxPaused}
            sendLabel={i18n.t(
              previousDispatch?.revision && canSend
                ? "mobile.openCodeNative.previous.send"
                : outboxPaused
                  ? "mobile.openCodeNative.composer.holdDraft"
                  : "mobile.openCodeNative.composer.send"
            )}
            reasonText={outboxPaused ? i18n.t("mobile.openCodeNative.composer.pausedShort") : null}
            onSend={() => void handleSend("queue")}
            onStop={handleInlineStop}
          />
        )}
      </div>
      {attachmentCurrent && attachmentPreview !== null && (
        <NativeAttachmentPreview
          frozenHostId={frozenHostId}
          sessionId={sessionId}
          name={attachmentPreview.name}
          path={attachmentPreview.path}
          onFileRejected={detachedContext.onFileRejected}
          expectedBinding={windowIdentity === undefined ? undefined : (readBinding ?? undefined)}
          windowIdentity={windowIdentity}
          onClose={() => setAttachmentPreview(null)}
        />
      )}
    </div>
  );
}

const RECEIPT_NEUTRAL = "mb-2 rounded-lg bg-[var(--cb)] px-3 py-2 text-xs text-[var(--tx)]";
const RECEIPT_ERR =
  "mb-2 rounded-lg bg-[var(--status-danger)]/10 px-3 py-2 text-xs text-[var(--status-danger)]";
const SMALL_BUTTON =
  "rounded-full bg-[var(--cb)] px-2 py-0.5 text-xs text-[var(--tx)] disabled:opacity-40";

/** 核对失败的中性原因词：**只描述「为什么没读到」**，不带任何「写没写出」的断言
 *  （那是发送语义的结论，R-1②）。未收录的码原样作为受控码展示。 */
function verifyCauseCopy(code: string | null): string {
  if (code === null) return i18n.t("mobile.openCodeNative.receipt.causeNetwork");
  switch (code.toUpperCase()) {
    case "OC_TRANSPORT_TIMEOUT":
    case "OC_TRANSPORT_FAILED":
    case "OC_UNAUTHORIZED":
      return i18n.t("mobile.openCodeNative.receipt.causeNetwork");
    case "OC_RESPONSE_INVALID":
    case "OC_RESPONSE_TOO_LARGE":
    case "OC_HTTP_STATUS":
      return i18n.t("mobile.openCodeNative.receipt.causeResponse");
    default:
      return i18n.t("mobile.openCodeNative.receipt.causeCode", { code });
  }
}

/** 「未确认动作」行核对后**读到但仍未收敛**的原因说明：先按受控错误码本地化，
 *  再按后端结果理由词（`reason_words`）映射；未收录的码一律用通用句——机器串不上屏。 */
const ANCHOR_REASON_KEYS: Record<string, string> = {
  write_refused: "mobile.openCodeNative.unresolvedActions.reason.writeRefused",
  native_id_absent: "mobile.openCodeNative.unresolvedActions.reason.nativeIdAbsent",
  readback_failed: "mobile.openCodeNative.unresolvedActions.reason.readbackFailed",
  result_unproven: "mobile.openCodeNative.unresolvedActions.reason.resultUnproven",
  already_settled: "mobile.openCodeNative.unresolvedActions.reason.alreadySettled",
  delivered_before_retract: "mobile.openCodeNative.unresolvedActions.reason.deliveredBeforeRetract",
  steered_interrupt: "mobile.openCodeNative.unresolvedActions.reason.steeredInterrupt",
};

function anchorVerifyReasonCopy(code: string | null): string {
  if (code === null)
    return i18n.t("mobile.openCodeNative.unresolvedActions.verifyStillUnconfirmed");
  const errorKey = nativeErrorKey(code);
  if (errorKey !== null) return i18n.t(errorKey);
  const reasonKey = ANCHOR_REASON_KEYS[code];
  if (reasonKey !== undefined) return i18n.t(reasonKey);
  return i18n.t("mobile.openCodeNative.unresolvedActions.verifyStillUnconfirmed");
}

/** 理由词后缀（受控词表外的词原样展示，便于排障；不编文案）。 */
function reasonSuffix(code: string | null): string {
  return code === null ? "" : `（${code}）`;
}

/** 未收敛动作的两个**显式**出口：只读核对 / 明确放弃。没有第三个（重发）出口。 */
function UnresolvedActions({
  verifying,
  verifyTestId,
  onVerify,
  onAbandon,
}: {
  verifying: boolean;
  verifyTestId: string;
  onVerify: () => void;
  onAbandon: () => void;
}) {
  return (
    <div className="mt-1 flex flex-wrap gap-2">
      <button
        type="button"
        data-testid={verifyTestId}
        disabled={verifying}
        onClick={onVerify}
        className={SMALL_BUTTON}
      >
        {verifying
          ? i18n.t("mobile.openCodeNative.receipt.verifying")
          : i18n.t("mobile.openCodeNative.receipt.verify")}
      </button>
      {/* 放弃**不**被在途核对禁用：核对请求可能永挂（无超时/abort），那时两个出口
          全不可用等于把用户锁死在页面上。放在途核对靠 handleAbandon 的代际闸作废。 */}
      <button
        type="button"
        data-testid="native-abandon"
        onClick={onAbandon}
        className={SMALL_BUTTON}
      >
        {i18n.t("mobile.openCodeNative.receipt.abandon")}
      </button>
    </div>
  );
}

/** 一组已答结果，挂在**原提问位置**（R5b 归位）。
 *
 *  纪律：
 *  - 沿用聊天里既有「过程折叠」形态：默认折叠，标题只写状态与答案条数；展开看全答案。
 *  - 只渲染官方 `answered` 的字段值；`cancelled`/`pending`/`unknown` 各说各话，不展示答案。
 *  - **内部字段不上屏**：不展示 formId、`q0` 之类键名。答案用「选项 label —— 题目文本」
 *    的形态渲染（题目文本来自同一投影里的 question 工具调用参数）；题目文本取不到时
 *    只显示答案值，绝不显示 `q0`。
 *  - 读不到（404/网络/他会话）只说这次没读到；不推断不存在或未答。 */
function QuestionResultBlock({ state }: { state: FormResultState }) {
  const [expanded, setExpanded] = useState(false);
  if (state.kind === "loading") {
    return (
      <p
        data-testid="native-form-result"
        data-state="loading"
        className="text-xs text-[var(--mut)]"
      >
        {i18n.t("mobile.openCodeNative.formResults.loading")}
      </p>
    );
  }
  if (state.kind === "error") {
    return (
      <p
        data-testid="native-form-result"
        data-state="not_read"
        role="status"
        aria-live="polite"
        className="text-xs text-[var(--status-warn)]"
      >
        {i18n.t("mobile.openCodeNative.formResults.notRead")}
      </p>
    );
  }
  const { result } = state;
  // 只渲染后端派生的可读答案（题目 + 选项 label）；`answers` 的键/值是协议内部形态，
  // 不直接上屏。缺 `readableAnswers`（旧后端）时按「无答案可展示」处理。
  const readable = result.readableAnswers ?? [];
  const statusLabel = formStatusLabel(result.status);
  const summary =
    result.status === "answered"
      ? i18n.t("mobile.openCodeNative.formResults.answeredSummary", {
          status: statusLabel,
          count: readable.length,
        })
      : statusLabel;
  return (
    <div
      data-testid="native-form-result"
      data-status={result.status}
      className="rounded-lg border border-[var(--cb)] bg-[var(--cb)]/50 px-2 py-1 text-xs"
    >
      <button
        type="button"
        data-testid="native-form-result-toggle"
        aria-expanded={expanded}
        onClick={() => setExpanded((value) => !value)}
        className="-mx-1 flex w-[calc(100%+8px)] items-center gap-1 rounded-lg px-1 py-0.5 text-left text-xs text-[var(--mut)] hover:bg-[var(--cb)]/60"
      >
        {expanded ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
        <span data-testid="native-form-result-status" data-status={result.status}>
          {summary}
        </span>
      </button>
      {expanded &&
        (result.status !== "answered" ? (
          <p className="mt-1 text-[var(--mut)]">
            {i18n.t("mobile.openCodeNative.formResults.noAnswerForStatus", { status: statusLabel })}
          </p>
        ) : readable.length === 0 ? (
          <p data-testid="native-form-result-empty" className="mt-1 text-[var(--mut)]">
            {i18n.t("mobile.openCodeNative.formResults.emptyAnswers")}
          </p>
        ) : (
          <ul className="mt-1 space-y-0.5">
            {readable.map((item, index) => (
              <li
                key={`${item.title}-${index}`}
                data-testid="native-form-result-answer"
                className="break-words text-[var(--tx)]"
              >
                <span className="text-[var(--mut)]">{item.title}</span>
                <span className="mx-1 text-[var(--mut)]">→</span>
                {item.answer}
              </li>
            ))}
          </ul>
        ))}
    </div>
  );
}

/** 结果内容稳定键：同一 formId 的 loading→ok 变化需要重挂，其余状态不变。 */
function stateKey(state: FormResultState): string {
  if (state.kind === "loading") return "loading";
  if (state.kind === "error") return "error";
  return `${state.result.formId}:${state.result.status}`;
}

/** 结果状态文案：四个词各有独立文案（unknown 与 cancelled 绝不合并）。 */
function formStatusLabel(status: FormResultStatus): string {
  switch (status) {
    case "answered":
      return i18n.t("mobile.openCodeNative.formResults.status.answered");
    case "cancelled":
      return i18n.t("mobile.openCodeNative.formResults.status.cancelled");
    case "pending":
      return i18n.t("mobile.openCodeNative.formResults.status.pending");
    case "unknown":
      return i18n.t("mobile.openCodeNative.formResults.status.unknown");
  }
}

/** 待答表单只读行：**能力未放行**时才走这里——如实说明限制与受控原因词，
 *  不挂可写卡（不假装能答）。`form.state` 恒 unknown，不当成「待答/已答」的证据。
 *  R3 复审 F1：绑定阻断的表单**不走这里**（题卡保持挂载、面板只加一句连接指针），
 *  本行只剩能力归因一种形态。 */
function PendingFormRow({
  item,
  blockedReason,
}: {
  item: Extract<PendingView, { kind: "form" }>;
  blockedReason: string | null;
}) {
  return (
    <div
      data-testid="native-pending-form"
      data-id={item.id}
      className="rounded-lg bg-[var(--cb)] px-2 py-1 text-xs"
    >
      <p className="text-[var(--tx)]">{item.title}</p>
      <p className="text-[var(--mut)]">{i18n.t("mobile.openCodeNative.pending.formReadOnly")}</p>
      <p data-testid="native-pending-form-blocked" className="text-[var(--status-warn)]">
        {blockedReason === null
          ? i18n.t("mobile.openCodeNative.questions.capabilityBlockedGeneric")
          : i18n.t("mobile.openCodeNative.questions.capabilityBlocked", {
              reason: blockedReason,
            })}
      </p>
      <p data-testid="native-pending-form-state" className="text-[var(--mut)]">
        {i18n.t("mobile.openCodeNative.pending.stateUnknown", { state: item.state })}
      </p>
    </div>
  );
}

/** 审批行：**点击决定本身就是明确确认**（不弹统一二次确认）。
 *
 *  - 只展示后端 `decisions` 中且对应能力已放行的 `once`/`always`/`reject`；
 *    `always` 单独走 `permission_always`（后端只放行子集时只渲染放行项）；
 *    能力门仍保留在 `handleDecide` 里作最后一道闸。
 *  - 视觉与 Claude Code 审批卡一致：组合 `InteractiveCard`（tone="approve"）——
 *    红边框/浅红底/呼吸红点/按钮网格；保留既有 data-testid 与无障碍钩子。
 *  - 已提交/已定案/未确认后**不再渲染**写入口（不是禁用）：未确认只留只读核对，绝不重发。 */
function PendingPermissionRow({
  item,
  allowedDecisions,
  disabledDecisions = [],
  bindingBlocked,
  readBlocked,
  deciding,
  verifying,
  note,
  onDecide,
  onVerify,
}: {
  item: Extract<PendingView, { kind: "permission" }>;
  allowedDecisions: DecisionWord[];
  /** R7（P1-4）：已兼容但当前临时受阻的审批决定词（渲染置灰按钮并给可见说明）。 */
  disabledDecisions?: DecisionWord[];
  bindingBlocked: boolean;
  /** I2：服务读取失败期间决定按钮已被撤下（会话级原因在面板错误块，行内不冒认归因）。 */
  readBlocked: boolean;
  deciding: DecisionWord | null;
  verifying: boolean;
  note: DecisionReceipt | null;
  onDecide: (decision: DecisionWord) => void;
  onVerify: (requestId: string, actionId: string) => Promise<void>;
}) {
  const locked =
    note !== null &&
    (note.kind === "submitted" || note.kind === "settled" || note.kind === "unknown");
  // 与 ApproveCard 同一红色 token（等待批准 = 红）
  const tone = toneTokens("approve");
  const visibleDecisions = allowedDecisions.length > 0 ? allowedDecisions : disabledDecisions;
  const decisionsTemporarilyDisabled =
    allowedDecisions.length === 0 && disabledDecisions.length > 0;

  return (
    <InteractiveCard
      tone="approve"
      testId="native-pending-permission"
      dataAttributes={{ id: item.id }}
      title={i18n.t("mobile.approve.waiting")}
      pulsing={!locked}
      actions={
        visibleDecisions.length > 0 && !locked ? (
          <div className="flex flex-wrap gap-1.5">
            {visibleDecisions.map((word) => (
              <button
                key={word}
                type="button"
                data-testid="native-decision"
                data-decision={word}
                disabled={deciding !== null || decisionsTemporarilyDisabled}
                onClick={() => {
                  if (decisionsTemporarilyDisabled) return;
                  onDecide(word);
                }}
                className={`approval-choice rounded-lg px-3 py-1.5 text-sm font-medium disabled:opacity-40 ${tone.action}`}
              >
                {deciding === word
                  ? i18n.t("mobile.openCodeNative.pending.deciding")
                  : word === "once"
                    ? i18n.t("mobile.openCodeNative.pending.decisionOnce")
                    : word === "reject"
                      ? i18n.t("mobile.openCodeNative.pending.decisionReject")
                      : i18n.t("mobile.openCodeNative.pending.decisionAlways")}
              </button>
            ))}
          </div>
        ) : undefined
      }
      footer={
        <>
          {/* 没有可提交的决定且还没有回执：R3 归因区分——绑定未确认是**连接受阻**
              （一句状态指针，原因只在绑定门），后端真没列出决定词才是「本端未放行」；
              I2：读取失败是**会话级**连接问题，面板错误块已解释一次，行内不再冒认
              「本端未放行」的原因（只吞掉这句错误归因，不新增第二处解释）。 */}
          {allowedDecisions.length === 0 && note === null && (
            <>
              {bindingBlocked ? (
                <p
                  data-testid="native-pending-permission-binding"
                  className="mt-0.5 text-[var(--mut)]"
                >
                  {i18n.t("mobile.openCodeNative.pending.permissionBindingBlocked")}
                </p>
              ) : (
                !readBlocked && (
                  <p
                    data-testid="native-pending-permission-readonly"
                    className="mt-0.5 text-[var(--mut)]"
                  >
                    {i18n.t("mobile.openCodeNative.pending.permissionReadOnly")}
                  </p>
                )
              )}
            </>
          )}
          {note !== null && (
            <DecisionNote
              requestId={item.id}
              note={note}
              verifying={verifying}
              onVerify={onVerify}
            />
          )}
        </>
      }
    >
      <p data-testid="native-pending-permission-title" className="mt-1 text-xs text-[var(--tx)]">
        {item.title}
      </p>
      {/* 永久允许是**持久规则写入**：在给出按钮前如实说明后果（不另弹二次确认） */}
      {allowedDecisions.includes("always") && !locked && (
        <>
          <p
            data-testid="native-pending-permission-always-hint"
            className="mt-1 text-[11px] text-[var(--mut)]"
          >
            {i18n.t("mobile.openCodeNative.pending.alwaysRuleHint")}
          </p>
          {/* 实际将保存的规则模式：如实标出放行范围（后端未声明/空数组时不渲染） */}
          {item.savePatterns !== undefined && item.savePatterns.length > 0 && (
            <p
              data-testid="native-pending-permission-always-patterns"
              className="mt-0.5 text-[11px] text-[var(--mut)]"
            >
              {i18n.t("mobile.openCodeNative.pending.alwaysRulePatterns", {
                patterns: item.savePatterns.join(", "),
              })}
            </p>
          )}
        </>
      )}
    </InteractiveCard>
  );
}

/** 公共核对区已解锁的同一动作不能继续锁住待审批卡。 */
function visibleDecisionNote(note: DecisionReceipt | undefined, concluded: ReadonlySet<string>) {
  return note?.kind === "unknown" && concluded.has(note.actionId) ? null : (note ?? null);
}

function DecisionNote({
  requestId,
  note,
  verifying,
  onVerify,
}: {
  requestId: string;
  note: DecisionReceipt;
  verifying: boolean;
  onVerify: (requestId: string, actionId: string) => Promise<void>;
}) {
  const copy = (() => {
    switch (note.kind) {
      case "submitted":
        return i18n.t(
          note.decision === "always"
            ? "mobile.openCodeNative.pending.decisionSubmittedAlways"
            : "mobile.openCodeNative.pending.decisionSubmitted"
        );
      case "settled":
        return i18n.t(
          note.decision === "always"
            ? "mobile.openCodeNative.pending.decisionSettledAlways"
            : "mobile.openCodeNative.pending.decisionSettled"
        );
      case "unknown":
        return i18n.t(
          note.accepted
            ? "mobile.openCodeNative.pending.decisionAcknowledged"
            : "mobile.openCodeNative.pending.decisionUnconfirmed"
        );
      case "rejected":
        return note.text;
    }
  })();
  return (
    <div className="mt-0.5">
      <p data-testid="native-decision-receipt" data-kind={note.kind} className="text-[var(--tx)]">
        {copy}
      </p>
      {/* 零写出/受控码：让用户能区分「确定没生效」与「网络抖动」（评审 M-7） */}
      {"code" in note && note.code != null && note.code !== "" && (
        <p data-testid="native-decision-receipt-code" className="text-[var(--mut)]">
          {i18n.t("mobile.openCodeNative.pending.decisionCode", { code: note.code })}
        </p>
      )}
      {note.kind === "unknown" && (
        <button
          type="button"
          data-testid="native-decision-verify"
          disabled={verifying}
          onClick={() => void onVerify(requestId, note.actionId)}
          className={SMALL_BUTTON}
        >
          {verifying
            ? i18n.t("mobile.openCodeNative.pending.decisionVerifying")
            : i18n.t("mobile.openCodeNative.pending.decisionVerify")}
        </button>
      )}
    </div>
  );
}

interface FirstRouteTarget {
  actionId: string;
  view: PublicNativeView;
  windowIdentity: string;
  hostId: string;
  pairingEpoch: number;
}

interface FirstInboxEdit extends FirstRouteTarget {
  item: InboxView;
  epoch: number;
  adopted: boolean;
  cancellation?: ActionView;
}

function nonBlankInboxField(value: unknown): boolean {
  return typeof value === "string" && value.trim().length > 0;
}

/** 仅核实读回来源。缺字段或已知共享均不为首次建行提供依据。 */
function isExclusivePhysicalTarget(view: PublicNativeView): boolean {
  const evidence = view.admissionEvidence ?? view.windowsAdmissionEvidence;
  return (
    view.attributionTrack === "physical_v2" &&
    view.route === "opencode_native" &&
    view.bindingRequired === false &&
    nonBlankInboxField(view.bindingToken) &&
    nonBlankInboxField(view.capabilityRevision) &&
    nonBlankInboxField(view.serviceId) &&
    nonBlankInboxField(view.serviceUrl) &&
    nonBlankInboxField(view.directory) &&
    Number.isSafeInteger(view.servicePid) &&
    (view.servicePid ?? 0) > 0 &&
    evidence?.ownership === "verified" &&
    (view.admissionEvidence?.sharedSession === undefined ||
      view.admissionEvidence.sharedSession === false) &&
    (view.windowsAdmissionEvidence?.sharedSession === undefined ||
      view.windowsAdmissionEvidence.sharedSession === false) &&
    (view.routeReasonCode == null || typeof view.routeReasonCode === "string") &&
    !isOwnershipRefusalCode(view.routeReasonCode)
  );
}

function isExclusivePhysicalInbox(view: PublicNativeView): boolean {
  return (
    isExclusivePhysicalTarget(view) &&
    !view.inboxUnavailable &&
    view.operationDecisions?.retract?.allowed === true &&
    operationState(view.operationDecisions?.retract, true, true) === "enabled"
  );
}

function fromAnotherInboxTarget(
  first: FirstInboxEdit,
  current: PublicNativeView,
  windowIdentity: string | undefined,
  hostId: string
): boolean {
  return (
    !isExclusivePhysicalInbox(current) ||
    fromAnotherRouteTarget(first, current, windowIdentity, hostId)
  );
}

function fromAnotherRouteTarget(
  first: FirstRouteTarget,
  current: PublicNativeView,
  windowIdentity: string | undefined,
  hostId: string
): boolean {
  const before = first.view;
  return (
    !isExclusivePhysicalTarget(current) ||
    windowIdentity !== first.windowIdentity ||
    hostId !== first.hostId ||
    currentConfirmedHostId() !== first.hostId ||
    currentPairingEpoch() !== first.pairingEpoch ||
    current.sessionId !== before.sessionId ||
    current.bindingToken !== before.bindingToken ||
    current.serviceId !== before.serviceId ||
    current.servicePid !== before.servicePid ||
    current.serviceUrl !== before.serviceUrl ||
    current.directory !== before.directory
  );
}

// 核对期间同号放弃不可用。即使 WebView 的响应体忽略 abort，也必须按时释放临时闸。
async function verifyOriginalWindowAction(actionId: string): Promise<ActionView> {
  const controller = new AbortController();
  let timer: ReturnType<typeof setTimeout> | undefined;
  const deadline = new Promise<never>((_, reject) => {
    timer = setTimeout(() => {
      controller.abort();
      reject(new DOMException("Timed out", "AbortError"));
    }, OPENCODE_VERIFY_TIMEOUT_MS);
  });
  try {
    return await Promise.race([verifyOpenCodeAction(actionId, controller.signal), deadline]);
  } finally {
    clearTimeout(timer);
  }
}

function originalWindowSource(
  item: OpenCodeActionAnchor,
  windowIdentity?: string
): string | undefined {
  return !windowIdentity ? item.windowIdentity : undefined;
}

function isInboxTransportFailure(error: unknown): boolean {
  if (isOpenCodeNoResponse(error)) return true;
  if (!(error instanceof ApiError) || error.status !== 409) return false;
  const code = nativeErrorCode(error);
  return (
    code === "OC_TRANSPORT_TIMEOUT" &&
    (error.data?.error === undefined || error.data.error === code) &&
    (error.data?.reasonCode === undefined || error.data.reasonCode === code)
  );
}

function inboxReadRefused(error: unknown): boolean {
  if (!(error instanceof ApiError) || isInboxTransportFailure(error)) return false;
  const code = nativeErrorCode(error);
  return (
    error.status === 401 ||
    error.status === 403 ||
    error.status === 404 ||
    error.status === 409 ||
    inboxTargetRefused(code)
  );
}

function inboxTargetRefused(code: string | null | undefined): boolean {
  return (
    code === "OC_UNAUTHORIZED" ||
    code === "OC_FORBIDDEN" ||
    code === "OC_RUNTIME_UNVERIFIED" ||
    code === "OC_BINDING_STALE" ||
    code === "OC_TARGET_CHANGED" ||
    code === "OC_ROUTE_WINDOW_MISMATCH" ||
    code === "OC_GENERATION_MISMATCH" ||
    code === "OC_SESSION_MISMATCH" ||
    code === "OC_DIRECTORY_MISMATCH" ||
    isOwnershipRefusalCode(code)
  );
}

function inboxAttachmentCount(item: InboxView): number | null {
  const n = item.attachmentCount;
  return typeof n === "number" && Number.isSafeInteger(n) && n >= 0 ? n : null;
}

function editableInboxItem(item: InboxView): boolean {
  return (
    item.delivery === "queue" &&
    (item.state === undefined || item.state === "waiting") &&
    item.retractReceiptAvailable !== false &&
    inboxAttachmentCount(item) !== null &&
    typeof item.text === "string" &&
    !!item.text.trim()
  );
}

/** inbox 行：`queue` = 排队待消费；`steer` = 打断注入（不同语义，必须两句话）。
 *  单行紧凑布局（对齐 Codex 队列行）：左侧位次、中间首行预览 + 字数、右侧动作按钮。
 *  撤回能力未放行时**不渲染撤回钮**，改为如实说明限制（不说「稍后再试」）。 */
function InboxRow({
  previewScope,
  previewRevision,
  previewUnavailable,
  item,
  position,
  canPromote,
  showPromote = false,
  review,
  retractBlockedReason,
  retracting,
  note,
  onRetract,
  onPromote,
  onReEdit,
}: {
  previewScope: string;
  previewRevision: number;
  previewUnavailable: boolean;
  item: InboxView;
  /** 原生 inbox 数组内的 1-based 位次（FIFO 呈现顺序，不是后端位次语义）。 */
  position: number;
  /** 插队（PATCH delivery=steer）：只对仍在排队的 queue 项开放。 */
  canPromote: boolean;
  showPromote?: boolean;
  review: ReactNode;
  retractBlockedReason: string | null;
  retracting: boolean;
  note:
    | "retracted"
    | "stillThere"
    | "storageUnavailable"
    | "reEditFailed"
    | "reEditConsumed"
    | "reviewAbandoned"
    | null;
  onRetract: () => void;
  onPromote: () => void;
  /** 「重新编辑」：面板负责防覆盖确认、撤回、有界核对与回填（子组件不改父状态）。 */
  onReEdit: () => void;
}) {
  const canRetract = retractBlockedReason === null;
  const count = inboxAttachmentCount(item);
  const summary = typeof item.text === "string" ? item.text.replace(/\s+/gu, " ").trim() : "";
  return (
    <div
      data-testid="native-inbox-item"
      data-id={item.id}
      data-delivery={item.delivery}
      className="composer-queue-row rounded-lg bg-[var(--cb)] px-2 py-1 text-xs"
    >
      <div className="flex flex-wrap items-center gap-1.5">
        <span
          data-testid={`inbox-position-${item.id}`}
          className="shrink-0 text-[var(--status-warn)]"
        >
          {i18n.t("mobile.openCodeNative.outbox.position", { n: position })}
        </span>
        {summary ? (
          <OpenCodeQueuePreview
            key={previewScope}
            itemRevision={item.objectRevision}
            snapshotRevision={previewRevision}
            source="inbox"
            id={item.id}
            position={i18n.t("mobile.openCodeNative.outbox.position", { n: position })}
            summary={summary}
            text={item.text}
            unavailable={previewUnavailable}
          />
        ) : (
          <span
            data-testid={`inbox-preview-${item.id}`}
            title={summary}
            className="min-w-0 flex-1 truncate text-[var(--tx)]"
          >
            {count
              ? i18n.t("mobile.openCodeNative.outbox.attachmentsOnly")
              : i18n.t("mobile.openCodeNative.inbox.textUnavailable")}
          </span>
        )}
        {count !== 0 && (
          <span className="shrink-0 text-[var(--mut)]">
            {count === null
              ? i18n.t("mobile.openCodeNative.inbox.unknownAttachments")
              : i18n.t("mobile.openCodeNative.outbox.attachments", { count })}
          </span>
        )}
        <span
          data-testid={`inbox-length-${item.id}`}
          className="shrink-0 text-[10px] text-[var(--mut)] tabular-nums opacity-70"
        >
          {i18n.t("mobile.openCodeNative.outbox.lengthChars", { n: [...summary].length })}
        </span>
        {/* 插队只给仍在排队的 queue 项（steer/steering 行已是打断交付，不再插队）。 */}
        {showPromote && (
          <button
            type="button"
            data-testid={`inbox-promote-${item.id}`}
            disabled={!canPromote}
            onClick={() => {
              if (canPromote) onPromote();
            }}
            className="shrink-0 underline disabled:opacity-50"
          >
            {i18n.t("mobile.openCodeNative.outbox.prioritize")}
          </button>
        )}
        {canRetract && editableInboxItem(item) && (
          <button
            type="button"
            data-testid={`inbox-reedit-${item.id}`}
            disabled={retracting}
            onClick={onReEdit}
            className="shrink-0 underline disabled:opacity-50"
          >
            {i18n.t("mobile.openCodeNative.outbox.reEdit")}
          </button>
        )}
        {canRetract ? (
          <button
            type="button"
            data-testid="native-inbox-retract"
            disabled={retracting}
            onClick={onRetract}
            className={`${SMALL_BUTTON} shrink-0`}
          >
            {retracting
              ? i18n.t("mobile.openCodeNative.inbox.retracting")
              : i18n.t("mobile.openCodeNative.inbox.retract")}
          </button>
        ) : (
          <span data-testid="native-inbox-retract-blocked" className="shrink-0 text-[var(--mut)]">
            {retractBlockedReason}
          </span>
        )}
      </div>
      {review}
      <p className="mt-0.5 text-[var(--mut)]">
        {/* 两种投递方式**必须两句话**：queue 是已交付、等回合结束；steer 是已交付、
            正在打断当前回合。都**不是**「没发出去/还在本地待发」——这一点曾是现场误判的根因。 */}
        {item.state === "steering" || item.delivery === "steer"
          ? i18n.t("mobile.openCodeNative.inbox.steer")
          : i18n.t("mobile.openCodeNative.inbox.queue")}
      </p>
      {canRetract && (item.retractReceiptAvailable === false || editableInboxItem(item)) && (
        <p className="mt-0.5 text-[var(--mut)]">
          {item.retractReceiptAvailable === false
            ? i18n.t("mobile.openCodeNative.inbox.receiptUnavailable")
            : i18n.t("mobile.openCodeNative.inbox.receiptRequired")}
        </p>
      )}
      {note !== null && (
        <p
          data-testid="native-inbox-note"
          data-note={note}
          className={note === "retracted" ? "text-[var(--status-good)]" : RECEIPT_NEUTRAL}
        >
          {note === "retracted"
            ? i18n.t("mobile.openCodeNative.inbox.retracted")
            : note === "reviewAbandoned"
              ? i18n.t("mobile.openCodeNative.inbox.reviewAbandoned")
              : note === "storageUnavailable"
                ? i18n.t("mobile.openCodeNative.receipt.actionStorageUnavailable")
                : i18n.t("mobile.openCodeNative.inbox.stillThere")}
        </p>
      )}
    </div>
  );
}

/** 原生窗口里的正文行：**复用既有正文渲染器 `renderBody`**（与 SessionDetail 同一实现），
 *  按 `kind` 分派而不是按 `role`——投影把 thinking/tool-call/tool-result 都记作
 *  `role:"assistant"`，只按 role 分支会把工具输出渲染成 assistant 散文（丢 `<pre>`、
 *  丢工具名、丢思考的弱化样式）。
 *
 *  R5c：附件行挂在**对应消息**下（按 `seq` 关联），只展示后端下发的受控元数据；
 *  `previewPath` 缺席时**没有**预览按钮（不伪造入口）。
 */
function FrozenLegacyPending({ sessionId }: { sessionId: string }) {
  const [result, setResult] = useState<number | "failed" | null>(null);
  useEffect(() => {
    const controller = new AbortController();
    void fetchFrozenOpenCodePendingCount(sessionId, controller.signal).then(
      (count) => {
        if (!controller.signal.aborted) setResult(count);
      },
      () => {
        if (!controller.signal.aborted) setResult("failed");
      }
    );
    return () => controller.abort();
  }, [sessionId]);

  if (result === null) return null;
  return (
    <p role="status" data-testid="native-frozen-legacy-pending" className="mt-1.5">
      {result === "failed"
        ? i18n.t("mobile.openCodeNative.route.frozenPendingReadFailed")
        : i18n.t("mobile.openCodeNative.route.frozenPending", { count: result })}
    </p>
  );
}

function NativeMessageRow({
  message,
  nativeId,
  renderBody,
  processFold,
  files,
  onPreview,
  questionResults = [],
}: {
  message: SessionMessage;
  nativeId?: string;
  renderBody: (message: SessionMessage, id?: string) => ReactNode;
  processFold?: NativeProcessFold;
  files: NativeFileView[];
  onPreview?: (name: string, path: string) => void;
  /** R5b 归位：按官方 `metadata.tool` 关联到这条提问的正式结果（可能不止一组）。 */
  questionResults?: FormResultState[];
}) {
  const isUser = message.role === "user";
  // 详情页的一键入口与行内按钮共用状态；独立面板沿用 wire 默认。
  const toggleable = isProcessKind(message.kind);
  const [expandedOverride, setExpandedOverride] = useState<boolean | null>(null);
  const collapsed =
    toggleable && (processFold?.isCollapsed(message) ?? expandedOverride ?? message.collapsed);
  const toggleCollapsed = () => {
    if (processFold) processFold.onToggle(message);
    else setExpandedOverride((v) => !(v ?? message.collapsed));
  };
  return (
    <li
      data-testid={`native-msg-${message.seq}`}
      data-native-id={nativeId}
      data-native-seq={message.seq}
      data-role={message.role}
      data-kind={message.kind}
      className={isUser ? "flex flex-col items-end" : "flex flex-col items-start"}
    >
      <div
        data-testid={`native-msg-body-${message.seq}`}
        className={
          isUser
            ? "max-w-[85%] rounded-2xl bg-[var(--btnp)]/15 px-3 py-1 text-sm text-[var(--tx)]"
            : "max-w-[85%] rounded-2xl bg-[var(--cb)]/60 px-3 py-1 text-sm text-[var(--tx)]"
        }
      >
        {toggleable ? (
          <>
            <button
              type="button"
              data-testid={`native-msg-${message.seq}-toggle`}
              aria-expanded={!collapsed}
              onClick={toggleCollapsed}
              className="-mx-1 flex w-[calc(100%+8px)] items-center gap-1 rounded-lg px-1 py-0.5 text-left text-xs text-[var(--mut)] hover:bg-[var(--cb)]/60 dark:hover:bg-[var(--btnp)]"
            >
              {collapsed ? <ChevronRight size={13} /> : <ChevronDown size={13} />}
              <span className="truncate">{collapsedLabel(message)}</span>
            </button>
            {!collapsed && <div className="mt-1">{renderBody(message, nativeId)}</div>}
          </>
        ) : (
          renderBody(message, nativeId)
        )}
      </div>
      {questionResults.length > 0 && (
        <div
          data-testid={`native-question-results-${message.seq}`}
          className="mt-1 w-full max-w-[85%] space-y-1"
        >
          {questionResults.map((state) => (
            <QuestionResultBlock key={`qr-${message.seq}-${stateKey(state)}`} state={state} />
          ))}
        </div>
      )}
      {files.length > 0 && (
        <ul
          data-testid={`native-msg-files-${message.seq}`}
          className="mt-1 flex max-w-[85%] flex-col items-end gap-1"
        >
          {files.map((file, index) => {
            // 预览只展示能读懂的文本或图片；未知类型仍保留附件元数据。
            const previewable =
              file.mime?.startsWith("text/") ||
              file.mime?.startsWith("image/") ||
              file.mime === "application/json";
            const previewPath = previewable ? file.previewPath : undefined;
            return (
              <li
                key={`${file.name}-${index}`}
                data-testid="native-file"
                data-name={file.name}
                data-mime={file.mime ?? ""}
                data-size={file.size ?? ""}
                className="flex max-w-full flex-wrap items-center gap-1 rounded-full bg-[var(--cb)] px-2 py-0.5 text-xs text-[var(--tx)]"
              >
                <span data-testid="native-file-name" className="max-w-[14rem] truncate">
                  {file.name}
                </span>
                {file.mime !== undefined && (
                  <span data-testid="native-file-mime" className="text-[var(--mut)]">
                    {file.mime}
                  </span>
                )}
                {file.size !== undefined && (
                  <span data-testid="native-file-size" className="text-[var(--mut)]">
                    {formatBytes(file.size)}
                  </span>
                )}
                {previewPath !== undefined && onPreview && (
                  <button
                    type="button"
                    data-testid="native-file-preview"
                    data-path={previewPath}
                    onClick={() => onPreview(file.name, previewPath)}
                    className="text-[var(--mut)] underline"
                  >
                    {i18n.t("mobile.openCodeNative.messages.preview")}
                  </button>
                )}
              </li>
            );
          })}
        </ul>
      )}
    </li>
  );
}

/** 附件预览的加载态（`FilePayload` 成功态原样保留，便于图片 object URL 回收）。 */
type AttachmentPreviewState =
  | { phase: "loading" }
  | { phase: "error"; reason?: string; retry?: boolean }
  | { phase: "ok"; payload: FilePayload };

/** 原生附件预览（R5c）：只读 `previewPath`，复用既有受控入口 `fetchFile`——
 *  不自行拼 URL、不读任意本机路径（后端只下发受控目录内的 canonical 路径）。 */
function NativeAttachmentPreview({
  frozenHostId,
  onFileRejected,
  expectedBinding,
  sessionId,
  name,
  path,
  windowIdentity,
  onClose,
}: {
  frozenHostId: string;
  onFileRejected?: (reason: FileReadRejection) => void;
  expectedBinding?: string;
  sessionId: string;
  name: string;
  path: string;
  /** P3-4b：逐窗归属——携带时后端以该窗已验原生 `directory` 解析相对路径；
   *  窗失效返回 404/409（走既有错误态），绝不回落全局 `session_source`。 */
  windowIdentity?: string;
  onClose: () => void;
}) {
  const [attempt, setAttempt] = useState(0);
  const [state, setState] = useState<AttachmentPreviewState>({ phase: "loading" });
  useEffect(() => {
    let alive = true;
    const epoch = currentPairingEpoch();
    let objectUrl: string | null = null;
    const ctrl = new AbortController();
    setState({ phase: "loading" });
    fetchFile(sessionId, path, {
      signal: ctrl.signal,
      windowIdentity,
      expectedBinding,
      identity: { expectedHostId: frozenHostId, agentType: "opencode" },
    })
      .then((payload) => {
        if (!alive) {
          if (payload.kind === "image") URL.revokeObjectURL(payload.url);
          return;
        }
        if (payload.kind === "image") objectUrl = payload.url;
        setState({ phase: "ok", payload });
      })
      .catch((e: unknown) => {
        if (!alive || ctrl.signal.aborted || currentPairingEpoch() !== epoch) return;
        if (windowIdentity && e instanceof ApiError) {
          const rejection = fileReadRejection(e.status, e.data);
          if (rejection) onFileRejected?.(rejection);
          const code = e.data?.reasonCode ?? e.data?.error;
          const reason =
            rejection ??
            (code === "host_unverified"
              ? "errHostUnverified"
              : code === "OC_READ_BUSY"
                ? "errReadBusy"
                : undefined);
          setState({ phase: "error", reason, retry: e.status === 503 });
        } else setState({ phase: "error" });
      });
    return () => {
      alive = false;
      ctrl.abort();
      if (objectUrl !== null) URL.revokeObjectURL(objectUrl);
    };
  }, [sessionId, path, windowIdentity, frozenHostId, expectedBinding, attempt, onFileRejected]);

  return (
    <div
      data-testid="native-file-preview-overlay"
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/50 p-4"
    >
      <div
        data-testid="native-file-preview-dialog"
        role="dialog"
        aria-modal="true"
        aria-label={i18n.t("mobile.preview.aria", { name })}
        className="flex max-h-[80vh] w-full max-w-lg flex-col overflow-hidden rounded-xl bg-[var(--cd)]"
      >
        <div className="flex items-center justify-between gap-2 border-b border-[var(--cb)] px-3 py-2">
          <span className="truncate text-sm text-[var(--tx)]">{name}</span>
          <button
            type="button"
            data-testid="native-file-preview-close"
            onClick={onClose}
            className={SMALL_BUTTON}
          >
            {i18n.t("mobile.preview.close")}
          </button>
        </div>
        <div className="overflow-auto p-3 text-sm text-[var(--tx)]">
          {state.phase === "loading" ? (
            <p data-testid="native-file-preview-loading">
              {i18n.t("mobile.openCodeNative.messages.previewLoading")}
            </p>
          ) : state.phase === "error" || state.payload.kind === "unsupported" ? (
            <p data-testid="native-file-preview-error">
              {state.phase === "error" && state.reason
                ? i18n.t(`mobile.preview.${state.reason}`)
                : i18n.t("mobile.openCodeNative.messages.previewFailed")}
              {state.phase === "error" && state.retry && (
                <button
                  type="button"
                  className={SMALL_BUTTON}
                  data-testid="native-file-preview-retry"
                  onClick={() => setAttempt((n) => n + 1)}
                >
                  {i18n.t("mobile.preview.retry")}
                </button>
              )}
            </p>
          ) : state.payload.kind === "image" ? (
            <img
              data-testid="native-file-preview-image"
              onError={() => setState({ phase: "error" })}
              src={state.payload.url}
              alt={name}
              className="max-w-full"
            />
          ) : (
            <pre data-testid="native-file-preview-text" className="break-words whitespace-pre-wrap">
              {state.payload.content}
            </pre>
          )}
        </div>
      </div>
    </div>
  );
}

function ConversationLocation({
  target,
  visible,
  children,
}: {
  target?: HTMLElement | null;
  visible: boolean;
  children: ReactNode;
}) {
  if (!visible) return null;
  return target ? createPortal(children, target) : children;
}
