/** Antigravity P1 资源域类型（与 Rust serde camelCase 对齐） */

export type AntigravityScope = "shared" | "cliOnly";

export interface AntigravityEntryRef {
  id: string;
  label: string;
  path?: string;
  scope: AntigravityScope | null;
  broken?: boolean;
}

export interface AntigravitySource {
  id: string;
  kind: "skill" | "mcp" | "plugin" | "rule" | "agent" | "hook" | string;
  name: string;
  origin: string;
  scope: AntigravityScope | null;
  managed: boolean;
  conflict: boolean;
  revision: string;
  externalModified?: boolean;
  pendingSync?: boolean;
  deployMissing?: boolean;
  sourceMissing?: boolean;
  sourceUnreadable?: boolean;
  reloadRequired?: boolean;
  description?: string | null;
  origins?: AntigravityEntryRef[];
}

export interface AntigravityResources {
  sources: AntigravitySource[];
  appInstalled: boolean;
  cliInstalled: boolean;
  skillWrite: boolean;
  mcpWrite: boolean;
}

export type AntigravitySkillAction =
  | { op: "import"; id: string }
  | { op: "assign"; id: string; revision: string; scope: AntigravityScope }
  | { op: "sync"; id: string; revision: string }
  | { op: "disable"; id: string; revision: string };

export interface McpFileRevision {
  pathKind: string;
  sha256: string;
  exists: boolean;
}

export interface AntigravityMcpServer {
  valid: boolean;
  transport: "stdio" | "http" | "invalid" | string;
  configured: boolean;
  enabled: boolean;
  disabled: boolean;
  connected: boolean | null;
  connection: "unknown" | string;
  command: string | null;
  args: string[];
  cwd: string | null;
  hasServerUrl: boolean;
  hasUrl: boolean;
  serverUrl: string | null;
  url: string | null;
  env: Record<string, string>;
  headers: Record<string, string>;
  hasOAuth?: boolean;
}

export interface AntigravityMcpFile {
  servers: Record<string, AntigravityMcpServer>;
  revision: McpFileRevision;
  lockedByPreset?: boolean;
  manualRecoveries?: import("@/lib/invokeError").AntigravityMcpManualRecoveryInfo[];
}

export type AntigravityMcpOp =
  | { op: "create"; name: string; server: Record<string, unknown> }
  | { op: "edit"; name: string; patch: Record<string, unknown> }
  | { op: "enable"; name: string }
  | { op: "disable"; name: string }
  | { op: "remove"; name: string };

export interface SyncIssue {
  extensionId: string;
  code: string;
  message: string;
  state: string;
}

export interface SyncReport {
  synced: string[];
  issues: SyncIssue[];
  cleanupWarnings?: import("@/lib/invokeError").CleanupWarningInfo[];
}

export interface AntigravityProject {
  id: string;
  path: string;
  name: string;
  selectedAt: string;
}

export interface AntigravityRestorePreviewItem {
  extensionId: string;
  action: "keep" | "restore" | "disable" | "migrate" | string;
  currentScope: AntigravityScope | null;
  targetScope: AntigravityScope | null;
}

export interface AntigravityRestorePreview {
  items: AntigravityRestorePreviewItem[];
  conflicts: string[];
  mcpAction: "keep" | "restore" | "conflict" | string | null;
  previewRevision?: string;
  touchesMcp?: boolean;
  mcpManualRecoveryBlocked?: boolean;
}

export interface AntigravityQuotaSnapshot {
  updatedAt: number;
  groups: {
    name: string;
    models: string[];
    buckets: { window: string; remainingFraction: number; resetTime: number | null }[];
  }[];
}

export interface AntigravityRemoteInstance {
  pid: number;
  generation: number;
  live: boolean;
  officialUrl: string | null;
}
