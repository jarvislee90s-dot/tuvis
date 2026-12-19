// M2 · Windows Codex App 纯文本路由的**服务端结论 → 文案**映射（桌面与移动端共用）。
//
// 设计依据：`docs/engineering/decisions/2026-12-09-codex-native-task4-5-dev-routing-design.md`
// §4「桌面和移动端投影」的「五种状态」与新增理由键全集。
//
// # 红线（不得违反）
//
// 1. **前端不决定路由**。本文件只把服务端已经算好的结论（`environment` /
//    `presentation` / `reasonCode`）翻译成文案；**不新增任何本地选路分支**，
//    不根据 `codexState.stale` / `availability` / `codexAdapt` 观察二次判路。
// 2. **机器码不上屏**。未知 `reasonCode` 保守落到「线程无资格」一句，不显示
//    backend debug 字符串。
// 3. **五个状态不合成一个「原生开关绿灯」**：偏好与环境可同时呈现；一个线程至多
//    有一种当前资格展示。
//
// 本文件是**纯函数 + 键表**：不含 React、不发请求、不读状态。放在 `src/lib/` 是
// 因为桌面诊断组件与移动端适配面板都要消费同一张表——两处各写一套映射必然漂移。
import i18n from "@/i18n";
import type { WindowsCodexTextStatus } from "@/lib/api/remote";

/** 精确原因码 → i18n 键（**显式 code→key 表**）。
 *
 * 键名一律以 `mobile.codex.windowsText.` 开头（设计 §4 的新增理由键全集）——桌面与
 * 移动端共用同一批键，不各写各的。
 * 表外的未知原因码 → 保守用 `threadIneligible`（不上屏机器码）。
 */
const REASON_KEY: Record<string, string> = {
  // 环境 / 装配 / 设置
  codex_windows_native_not_assembled: "mobile.codex.windowsText.notAssembled",
  codex_windows_text_routes_disabled: "mobile.codex.windowsText.routesDisabled",
  codex_windows_text_settings_unavailable: "mobile.codex.windowsText.settingsUnavailable",
  codex_windows_text_write_gated: "mobile.codex.windowsText.writeGated",
  // 票据 / 路由变更
  codex_windows_text_offer_invalid: "mobile.codex.windowsText.offerChanged",
  codex_send_route_changed: "mobile.codex.windowsText.offerChanged",
  // 作用域 / 身份
  nq_device_not_approved: "mobile.codex.windowsText.scopeUnverified",
  nq_thread_not_approved: "mobile.codex.windowsText.scopeUnverified",
  nq_not_app_session: "mobile.codex.windowsText.scopeUnverified",
  nq_thread_missing: "mobile.codex.windowsText.scopeUnverified",
  nq_reparse_or_cross_root: "mobile.codex.windowsText.scopeUnverified",
  // 线程状态
  nq_thread_busy: "mobile.codex.windowsText.threadBusy",
  nq_thread_idle_unproven: "mobile.codex.windowsText.idleUnproven",
  nq_formal_history_unavailable: "mobile.codex.windowsText.formalHistoryUnavailable",
  // 宿主 / CLI
  nq_official_host_missing: "mobile.codex.windowsText.hostUnverified",
  nq_official_host_ambiguous: "mobile.codex.windowsText.hostUnverified",
  nq_package_cli_unverified: "mobile.codex.windowsText.hostUnverified",
  nq_cli_not_in_package: "mobile.codex.windowsText.hostUnverified",
  nq_cli_digest_mismatch: "mobile.codex.windowsText.hostUnverified",
  nq_cli_queue_unsupported: "mobile.codex.windowsText.hostUnverified",
  // IPC 兼容（仅 Scoped 兼容资格结果）
  capability_unverified: "mobile.codex.windowsText.ipcSendUnverified",
  capability_unavailable: "mobile.codex.windowsText.ipcSendUnavailable",
  // 账本 / 暂停
  nq_ticket_store_unavailable: "mobile.codex.windowsText.ledgerUnavailable",
  // 普通形态：未决屏障与数据根未隔离（与 M1 同一口径的精确原因）。
  nq_action_unresolved: "mobile.codex.windowsText.actionUnresolved",
  nq_data_root_not_isolated: "mobile.codex.windowsText.dataRootNotIsolated",
  codex_desktop_paused: "mobile.codex.windowsText.desktopPaused",
  queue_paused: "mobile.codex.windowsText.paused",
};

/**
 * 精确原因码 → 文案（**保守**：表外一律「线程无资格」，不上屏机器码）。
 *
 * `null` / 空串 → `null`（没有原因就不编一个）。
 */
export function windowsCodexTextReasonCopy(reasonCode: string | null | undefined): string | null {
  if (!reasonCode) return null;
  const key = REASON_KEY[reasonCode] ?? "mobile.codex.windowsText.threadIneligible";
  return i18n.t(key);
}

/**
 * 「五种状态」的**当前资格**文案（服务端 `presentation` 驱动）。
 *
 * - `native_ready` → 可发送到当前 Codex App 原线程；
 * - `ipc_compat` → 本次使用已验证的 Desktop IPC 文本兼容路由；
 * - `thread_ineligible` → 当前线程不可发送（另读 `reasonCode` 给精确原因）；
 * - 缺席 → `null`（未查线程，**不猜**）。
 */
export function windowsCodexTextPresentationCopy(
  projection: WindowsCodexTextStatus | null | undefined
): string | null {
  if (!projection) return null;
  switch (projection.presentation) {
    case "native_ready":
      return i18n.t("mobile.codex.windowsText.nativeReady");
    case "ipc_compat":
      return i18n.t("mobile.codex.windowsText.ipcCompat");
    case "thread_ineligible":
      return i18n.t("mobile.codex.windowsText.threadIneligible");
    default:
      return null;
  }
}

/**
 * 诊断**细码** → i18n 键（显式 code→key 表；表外一律 `null`，不上屏机器码）。
 *
 * 细码与主码是两层：主码（`reasonCode`）给保守结论，细码说明到底缺什么。
 * 普通形态下主码常被压成 `nq_package_cli_unverified`，用户需要细码才知道
 * 该去登记证据、重新探测，还是等探针窗口过去。
 */
const DIAGNOSTIC_KEY: Record<string, string> = {
  // 语义证据（第三档）
  write_evidence_pending: "mobile.codex.windowsText.evidencePending",
  evidence_revoked: "mobile.codex.windowsText.evidenceRevoked",
  evidence_corrupted: "mobile.codex.windowsText.evidenceCorrupted",
  // 宿主 / 同包 CLI 身份
  package_family_mismatch: "mobile.codex.windowsText.packageFamilyMismatch",
  cli_outside_package: "mobile.codex.windowsText.cliOutsidePackage",
  // 契约形状
  argv_contract_missing: "mobile.codex.windowsText.argvContractMissing",
  queue_storage_changed: "mobile.codex.windowsText.queueStorageChanged",
  formal_records_changed: "mobile.codex.windowsText.formalRecordsChanged",
  // 探针窗口（不是授权判定）
  probe_in_flight: "mobile.codex.windowsText.probeInFlight",
  probe_unavailable: "mobile.codex.windowsText.probeUnavailable",
};

/**
 * 诊断细码 → 精确文案（表外 `null`：宁可不显示，也不上屏机器码）。
 */
export function windowsCodexTextDiagnosticCopy(
  diagnosticCode: string | null | undefined
): string | null {
  if (!diagnosticCode) return null;
  const key = DIAGNOSTIC_KEY[diagnosticCode];
  return key ? i18n.t(key) : null;
}

/**
 * 偏好开启句（原生偏好生效时）。
 *
 * 偏好开启 ≠ 环境已启用：两者分开呈现，**不合成一个绿灯**。
 */
export function windowsCodexTextPreferenceCopy(
  projection: WindowsCodexTextStatus | null | undefined
): string | null {
  if (!projection) return null;
  if (!projection.preferences) return null;
  if (!projection.preferences.nativeThread.effective) return null;
  return i18n.t("mobile.codex.windowsText.preferenceOn");
}

/**
 * 环境未启用文案（`environment=inactive`）。
 *
 * **只在这一个环境事实下**给「草稿仍保存在本机」这句——其它拒绝原因（线程忙、
 * 宿主未证等）走精确原因码文案，不冒充「环境未启用」。
 */
export function windowsCodexTextEnvironmentCopy(
  projection: WindowsCodexTextStatus | null | undefined
): string | null {
  if (!projection) return null;
  if (projection.environment !== "inactive") return null;
  return i18n.t("mobile.codex.windowsText.environmentInactive");
}

/**
 * 诊断分组用：专用环境已启用（`scoped_native`）。
 */
export function windowsCodexTextScopedRuntimeCopy(
  projection: WindowsCodexTextStatus | null | undefined
): string | null {
  if (!projection) return null;
  if (projection.environment !== "scoped_native") return null;
  return i18n.t("mobile.codex.windowsText.scopedRuntime");
}
