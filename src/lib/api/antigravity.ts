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
  { pid, generation }: AntigravityRemoteInstance,
  url: string | null
) {
  return invoke<void>("change_antigravity_target", { pid, generation, url });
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
