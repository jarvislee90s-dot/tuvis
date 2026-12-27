import { invoke } from "@tauri-apps/api/core";
import type {
  AntigravityMcpFile,
  AntigravityMcpOp,
  AntigravityProject,
  AntigravityQuotaSnapshot,
  AntigravityRemoteInstance,
  AntigravityResources,
  AntigravityRestorePreview,
  AntigravitySkillAction,
  AntigravitySource,
  SyncReport,
} from "@/types/antigravity";
import type { McpFileRevision } from "@/types/antigravity";

export async function listAntigravityResources(projectId?: string): Promise<AntigravityResources> {
  return await invoke<AntigravityResources>("list_antigravity_resources", {
    args: { projectId: projectId ?? null },
  });
}

export async function listAntigravityProjects(): Promise<AntigravityProject[]> {
  return await invoke<AntigravityProject[]>("list_antigravity_projects");
}

export async function selectAntigravityProject(): Promise<AntigravityProject | null> {
  return await invoke<AntigravityProject | null>("select_antigravity_project");
}

export async function changeAntigravitySkill(action: AntigravitySkillAction): Promise<SyncReport> {
  return await invoke<SyncReport>("change_antigravity_skill", { action });
}

export async function listAntigravityMcp(): Promise<AntigravityMcpFile> {
  return await invoke<AntigravityMcpFile>("list_antigravity_mcp");
}

export async function changeAntigravityMcp(
  op: AntigravityMcpOp,
  revision: McpFileRevision
): Promise<McpFileRevision> {
  return await invoke<McpFileRevision>("change_antigravity_mcp", { op, revision });
}

export async function checkAntigravityDeployments(): Promise<string[]> {
  return await invoke<string[]>("check_antigravity_deployments");
}

export async function listAntigravityPresetScopes(
  presetId: string
): Promise<{ scopes: Record<string, string> }> {
  return await invoke<{ scopes: Record<string, string> }>("list_antigravity_preset_scopes", {
    presetId,
  });
}

export type { AntigravitySource };

export async function previewAntigravityRestore(): Promise<AntigravityRestorePreview> {
  return await invoke<AntigravityRestorePreview>("preview_antigravity_restore");
}

export async function listAntigravityMcpManualRecoveries(): Promise<
  import("@/lib/invokeError").AntigravityMcpManualRecoveryInfo[]
> {
  return await invoke("list_antigravity_mcp_manual_recoveries");
}

export async function confirmAntigravityMcpManualRecovery(
  expectedRevision?: string,
  expectedKeys?: string[]
): Promise<AntigravityMcpFile> {
  return await invoke<AntigravityMcpFile>("confirm_antigravity_mcp_manual_recovery", {
    expectedRevision: expectedRevision ?? null,
    expectedKeys: expectedKeys ?? null,
  });
}

export async function migrateLegacyAntigravityMcpRecoveries(
  items: import("@/lib/invokeError").AntigravityMcpManualRecoveryInfo[]
): Promise<import("@/lib/invokeError").AntigravityMcpManualRecoveryInfo[]> {
  return await invoke("migrate_legacy_antigravity_mcp_recoveries", { items });
}

export async function listAntigravityCleanupWarnings(): Promise<
  import("@/lib/invokeError").CleanupWarningInfo[]
> {
  return await invoke("list_antigravity_cleanup_warnings");
}

export async function dismissAntigravityCleanupWarnings(keys?: string[]): Promise<void> {
  await invoke("dismiss_antigravity_cleanup_warnings", { keys });
}

export const ANTIGRAVITY_CHANGED_EVENT = "tuvis:antigravity-changed";

/** 通用导入/安装等入口改动仓库后通知专属面板重新查询正式状态 */
export function notifyAntigravityChanged() {
  if (typeof window !== "undefined") {
    window.dispatchEvent(new Event(ANTIGRAVITY_CHANGED_EVENT));
  }
}

export function refreshAntigravityQuota() {
  return invoke<AntigravityQuotaSnapshot>("refresh_antigravity_quota");
}

export function listAntigravityInstances() {
  return invoke<AntigravityRemoteInstance[]>("list_antigravity_instances");
}

export function changeAntigravityTarget(
  { pid, generation }: Pick<AntigravityRemoteInstance, "pid" | "generation">,
  url: string | null
) {
  return invoke<void>("change_antigravity_target", { pid, generation, url });
}

/** 只打开后端已保存的官方入口；前端不提交地址。 */
export function openAntigravityOfficial() {
  return invoke<void>("open_antigravity_official");
}

export type SharedMode = "off" | "attach" | "auto-start";
export interface SharedView {
  mode: SharedMode | "unset";
  revision: string;
  owned: boolean;
  supported: boolean;
}

export function readAgyShared() {
  return invoke<SharedView>("read_agy_shared");
}

export function changeAgyShared(expected: string, mode: SharedMode | "restore") {
  return invoke<SharedView>("change_agy_shared", { expected, mode });
}

export type CliWindow = { sessionId: string; pid: number; project: string };
export const listAgyCliWindows = () => invoke<CliWindow[]>("list_agy_cli_windows");
export const checkAgyCliConnection = (sessionId: string) =>
  invoke<"shared" | "unverified">("check_agy_cli_connection", { sessionId });

const CLI_CONNECTION_DIAGNOSTIC_STATUSES = [
  "shared",
  "board_unavailable",
  "window_missing",
  "window_ambiguous",
  "project_unverified",
  "invalid_selection",
  "process_unverified",
  "generation_changed",
  "frame_unavailable",
  "signature_pending",
  "signature_unverified",
  "window_changed",
  "observation_changed",
  "root_mismatch",
  "peer_busy",
  "peer_unverified",
  "worker_unavailable",
  "shared_unset",
  "statusline_missing",
  "statusline_user_custom",
  "listener_missing",
  "listener_version_mismatch",
  "frame_waiting",
  "body_unreadable",
  "send_channel_missing",
  "contract_unknown",
  "contract_incompatible",
  "service_not_started",
  "service_starting",
  "service_changed",
  "service_program_stale",
  "service_untrusted",
  "service_auth_timeout",
  "service_auth_rejected",
  "service_unreachable",
  "window_not_connected",
  "window_before_config",
  "observer_no_record",
] as const;

export type CliConnectionDiagnosticStatus = (typeof CLI_CONNECTION_DIAGNOSTIC_STATUSES)[number];

export async function diagnoseAgyCliConnection(
  sessionId: string
): Promise<CliConnectionDiagnosticStatus | undefined> {
  const payload = await invoke<unknown>("diagnose_agy_cli_connection", { sessionId });
  if (typeof payload !== "object" || !payload || Array.isArray(payload) || !("status" in payload)) {
    return undefined;
  }
  // 只把枚举值交给界面，不能把 IPC 诊断错误原文或其它字段转成用户文案。
  return CLI_CONNECTION_DIAGNOSTIC_STATUSES.find((status) => status === payload.status);
}

interface AgyServiceImpact {
  activeTurns?: number | null;
  otherConnectedClients?: number | null;
  pendingActions?: number | null;
  officialHelpVerified?: boolean;
}
export interface AgyCliSetupStatus extends AgyServiceImpact {
  shared: "unset" | "off" | "attach" | "auto-start" | string;
  sharedEnabled: boolean;
  statusline: "managed" | "missing" | "userCustom" | "invalidJson" | string;
  listener: "present" | "missing" | "versionMismatch" | string;
  window: "verified" | "unverified" | "unselected" | string;
  peer: "connected" | "unconnected" | string;
  body: "readable" | "summary" | string;
  send: "dev_test" | "unavailable" | string;
  sendReason?: string;
  owned: boolean;
  supported: boolean;
  takeoverEnabled?: boolean;
  sharedMode?: string;
  configIntegrity?: string;
  observerState?: string;
  actionPending?: boolean;
  diagStage?: string | null;
  serviceState?: string;
  recoveryPrompt?: string;
  safeStopAvailable?: boolean;
}

export interface AgyCliSetupResult {
  shared: string;
  sharedOutcome: string;
  sharedState: string;
  hookState: string;
  statuslineState: string;
  hookOutcome: string;
  statuslineOutcome: string;
  hookError?: string | null;
  statuslineError?: string | null;
  statusline: string;
  listener: string;
  statuslineSnapshot?: string;
}

export interface AgyCliRestoreResult {
  shared: string;
  sharedOutcome: string;
  hookState: string;
  statuslineState: string;
  hookRemoved: number;
  statuslineRemoved: boolean;
  statuslineOutcome?: string;
}

export const readAgyCliSetup = (sessionId?: string) =>
  invoke<AgyCliSetupStatus>("read_antigravity_cli_setup", {
    sessionId: sessionId ?? null,
  });
export interface AgyServiceRecoveryStatus extends AgyServiceImpact {
  serviceState: string;
  recoveryPrompt: string;
  needsRecovery: boolean;
  safeStopAvailable: boolean;
  canResumeSend: boolean;
  reopenWindow: boolean;
}
export const recheckAgyService = () =>
  invoke<AgyServiceRecoveryStatus>("recheck_antigravity_service");
export const configureAgyCli = () => invoke<AgyCliSetupResult>("configure_antigravity_cli");
export const restoreAgyCliConfig = () =>
  invoke<AgyCliRestoreResult>("restore_antigravity_cli_config");

export interface AgyDevTestState {
  buildAllowed: boolean;
  enabled: boolean;
  deviceKey?: string | null;
  deviceId?: string | null;
  deviceInvalid?: boolean;
  hostId?: string | null;
  sessionId?: string | null;
  hostWide?: boolean;
}

export const readAgyDevTest = () => invoke<AgyDevTestState>("read_antigravity_dev_test");
export const setAgyDevTest = (
  enabled: boolean,
  sessionId: string,
  deviceId?: string | null,
  allowHostWide = false
) =>
  invoke<AgyDevTestState>("set_antigravity_dev_test", {
    enabled,
    sessionId,
    deviceId: deviceId ?? null,
    allowHostWide,
  });

export interface AgyCliRepairResult {
  cliOk: boolean;
  shared: string;
  sharedOutcome: string;
  hookState: string;
  statuslineState: string;
  listener: string;
  statuslineSnapshot: string;
  configIntegrity: string;
  repaired: boolean;
  installedHelper?: string;
}

export const repairAgyCliConfig = () => invoke<AgyCliRepairResult>("repair_antigravity_cli_config");
