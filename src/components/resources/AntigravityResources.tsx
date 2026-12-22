import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { toast } from "sonner";
import { invoke } from "@tauri-apps/api/core";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { ToolIcon } from "@/components/common/ToolIcon";
import {
  extractAllAntigravityMcpManualRecoveries,
  formatInvokeError,
  hasErrorCode,
  type AntigravityMcpManualRecoveryInfo,
  type CleanupWarningInfo,
} from "@/lib/invokeError";
import {
  addAntigravityMcpRecoveries,
  cleanupWarningKey,
  confirmAndClearAntigravityMcpRecoveries,
  mergeCleanupWarnings,
  refreshAntigravityMcpRecoveries,
  setAntigravityMcpRecoveriesFromBackend,
  useAntigravityMcpRecoveries,
  useAntigravityMcpRecoveryEpoch,
  useAntigravityMcpRecoveryReadFailed,
} from "@/lib/antigravityRecovery";
import { AntigravityManualRecoveryBanner } from "@/components/resources/AntigravityManualRecoveryBanner";
import { AntigravityCleanupWarningsBanner } from "@/components/resources/AntigravityCleanupWarningsBanner";
import {
  ANTIGRAVITY_CHANGED_EVENT,
  changeAntigravityMcp,
  changeAntigravitySkill,
  dismissAntigravityCleanupWarnings,
  listAntigravityCleanupWarnings,
  checkAntigravityDeployments,
  listAntigravityMcp,
  listAntigravityProjects,
  listAntigravityResources,
  notifyAntigravityChanged,
  selectAntigravityProject,
} from "@/lib/api/antigravity";
import type {
  AntigravityMcpFile,
  AntigravityMcpServer,
  AntigravityProject,
  AntigravityResources as AntigravityResourcesPayload,
  AntigravityScope,
  AntigravitySource,
} from "@/types/antigravity";

/** 资源作用域选择器：只提供已证实的两个范围；仅 App 不提供。 */
export function ScopePicker({
  canWrite,
  onChoose,
}: {
  canWrite: boolean;
  onChoose: (scope: "shared" | "cliOnly") => void;
}) {
  const { t } = useTranslation();
  return (
    <div className="flex items-center gap-1" data-testid="antigravity-scope-picker">
      <Button
        size="sm"
        variant="outline"
        className="h-6 px-2 text-[10px]"
        disabled={!canWrite}
        onClick={() => onChoose("shared")}
      >
        {t("resources.antigravity.sharedScope")}
      </Button>
      <Button
        size="sm"
        variant="outline"
        className="h-6 px-2 text-[10px]"
        disabled={!canWrite}
        onClick={() => onChoose("cliOnly")}
      >
        {t("resources.antigravity.cliOnlyScope")}
      </Button>
    </div>
  );
}

const EMPTY_DATA: AntigravityResourcesPayload = {
  sources: [],
  appInstalled: false,
  cliInstalled: false,
  skillWrite: false,
  mcpWrite: true,
};

const EMPTY_MCP: AntigravityMcpFile = {
  servers: {},
  revision: { pathKind: "global", sha256: "", exists: false },
};

const REDACTED = "__TU_ANTIGRAVITY_REDACTED__";

interface McpDraft {
  command: string;
  args: string;
  cwd: string;
  serverUrl: string;
  url: string;
  env: string;
  headers: string;
}

const EMPTY_ARG_TOKEN = '""';

/** 一行一个参数；空文本=无参数，空参数写作 ""；以引号开头的参数用可逆 JSON 字符串编码。 */
function argsToDraft(args: string[]): string {
  return args
    .map((arg) => {
      if (arg === "") return EMPTY_ARG_TOKEN;
      if (arg.startsWith('"') || arg.includes("\n") || arg.includes("\r")) {
        return JSON.stringify(arg);
      }
      return arg;
    })
    .join("\n");
}

function parseArgsDraft(text: string): string[] {
  const normalized = text.replace(/\r\n?/g, "\n");
  if (normalized === "") return [];
  return normalized.split("\n").map((line) => {
    if (line === EMPTY_ARG_TOKEN) return "";
    if (line.startsWith('"')) {
      try {
        const parsed: unknown = JSON.parse(line);
        if (typeof parsed === "string") return parsed;
      } catch {
        // 非法 JSON 行按原文保留，交由后端/用户核对
      }
    }
    return line;
  });
}

function toMcpDraft(server: AntigravityMcpServer): McpDraft {
  return {
    command: server.command ?? "",
    // 一行一个参数，保留单个参数内空格与空参边界
    args: argsToDraft(server.args ?? []),
    cwd: server.cwd ?? "",
    serverUrl: server.serverUrl ?? "",
    url: server.url ?? "",
    env: Object.entries(server.env ?? {})
      .map(([k, v]) => `${k}=${v}`)
      .join("\n"),
    headers: Object.entries(server.headers ?? {})
      .map(([k, v]) => `${k}=${v}`)
      .join("\n"),
  };
}

function isPlaceholder(value: string): boolean {
  return value === REDACTED || value.includes("••••");
}

/** 解析 KEY=VALUE 文本；仅返回行号错误，不回显用户输入值。 */
function parseLineMap(text: string): Record<string, string> | { errorLine: number } {
  const out: Record<string, string> = {};
  const lines = text.split("\n");
  for (let i = 0; i < lines.length; i += 1) {
    const line = lines[i].endsWith("\r") ? lines[i].slice(0, -1) : lines[i];
    if (!line.trim()) continue;
    const idx = line.indexOf("=");
    if (idx <= 0) return { errorLine: i + 1 };
    const key = line.slice(0, idx).trim();
    if (!key) return { errorLine: i + 1 };
    // 只规范化键名，等号之后的值保留用户明确输入的前后空格。
    out[key] = line.slice(idx + 1);
  }
  return out;
}

function changedFieldKeys(initial: McpDraft, draft: McpDraft): (keyof McpDraft)[] {
  const keys: (keyof McpDraft)[] = ["command", "args", "cwd", "serverUrl", "url", "env", "headers"];
  return keys.filter((key) => initial[key] !== draft[key]);
}

function parseError(value: Record<string, string> | { errorLine: number }): number | null {
  const line = (value as { errorLine?: unknown }).errorLine;
  return typeof line === "number" ? line : null;
}

function diffLineMap(
  initialText: string,
  draftText: string
): { set: Record<string, string>; remove: string[] } | { errorLine: number } | "redacted" {
  const initial = parseLineMap(initialText);
  const initialErr = parseError(initial);
  if (initialErr !== null) return { errorLine: initialErr };
  const draft = parseLineMap(draftText);
  const draftErr = parseError(draft);
  if (draftErr !== null) return { errorLine: draftErr };
  const initialMap = initial as Record<string, string>;
  const draftMap = draft as Record<string, string>;
  const set: Record<string, string> = {};
  for (const [key, value] of Object.entries(draftMap)) {
    if (isPlaceholder(value)) {
      if (initialMap[key] === value) continue; // 未修改的脱敏占位不提交
      return "redacted";
    }
    if (initialMap[key] !== value) set[key] = value;
  }
  const remove = Object.keys(initialMap).filter((key) => !(key in draftMap));
  return { set, remove };
}

function buildMcpPatch(
  initial: McpDraft,
  draft: McpDraft
): Record<string, unknown> | "redacted" | { errorLine: number } {
  const patch: Record<string, unknown> = {};
  if (draft.command !== initial.command) patch.command = draft.command;
  if (draft.args !== initial.args) {
    const args = parseArgsDraft(draft.args);
    if (args.some(isPlaceholder)) return "redacted";
    patch.args = args;
  }
  if (draft.cwd !== initial.cwd) patch.cwd = draft.cwd;
  if (draft.serverUrl !== initial.serverUrl) {
    if (isPlaceholder(draft.serverUrl)) return "redacted";
    patch.serverUrl = draft.serverUrl;
  }
  if (draft.url !== initial.url) {
    if (isPlaceholder(draft.url)) return "redacted";
    patch.url = draft.url;
  }
  if (draft.env !== initial.env) {
    const diff = diffLineMap(initial.env, draft.env);
    if (diff === "redacted") return "redacted";
    if ("errorLine" in diff) return diff;
    if (Object.keys(diff.set).length > 0) patch.env = diff.set;
    if (diff.remove.length > 0) patch.removeEnv = diff.remove;
  }
  if (draft.headers !== initial.headers) {
    const diff = diffLineMap(initial.headers, draft.headers);
    if (diff === "redacted") return "redacted";
    if ("errorLine" in diff) return diff;
    if (Object.keys(diff.set).length > 0) patch.headers = diff.set;
    if (diff.remove.length > 0) patch.removeHeaders = diff.remove;
  }
  return patch;
}

const REDACTED_FIELDS: (keyof McpDraft)[] = ["args", "serverUrl", "url", "env", "headers"];

/** 脱敏字段在 DTO 上与实际外部改动同形，需保守标为「无法比对」。 */
function fieldContainsPlaceholder(draft: McpDraft, field: keyof McpDraft): boolean {
  if (field === "env" || field === "headers") {
    const parsed = parseLineMap(draft[field]);
    if (parseError(parsed) !== null) return false;
    return Object.values(parsed as Record<string, string>).some(isPlaceholder);
  }
  if (field === "args") {
    return draft.args.split("\n").some(isPlaceholder);
  }
  return isPlaceholder(draft[field]);
}

/** 三方合并行映射：以最新配置为基线，仅重放用户相对旧基线的改动（含删除）。 */
function mergeLineMap(initialText: string, draftText: string, latestText: string): string {
  const initial = parseLineMap(initialText);
  const draft = parseLineMap(draftText);
  const latest = parseLineMap(latestText);
  if (parseError(initial) !== null || parseError(draft) !== null || parseError(latest) !== null) {
    return draftText; // 保留用户草稿，交给保存前校验提示
  }
  const initialMap = initial as Record<string, string>;
  const draftMap = draft as Record<string, string>;
  const result: Record<string, string> = { ...(latest as Record<string, string>) };
  for (const [key, value] of Object.entries(draftMap)) {
    if (value !== initialMap[key]) result[key] = value;
  }
  for (const key of Object.keys(initialMap)) {
    if (!(key in draftMap)) delete result[key];
  }
  return Object.entries(result)
    .map(([k, v]) => `${k}=${v}`)
    .join("\n");
}

function mergeDraftField(
  field: keyof McpDraft,
  initial: McpDraft,
  draft: McpDraft,
  latest: McpDraft
): string {
  if (field === "env" || field === "headers") {
    return mergeLineMap(initial[field], draft[field], latest[field]);
  }
  return draft[field] !== initial[field] ? draft[field] : latest[field];
}

export interface AntigravityResourcesProps {
  mode?: "full" | "mcp-only" | "external-only" | "compact-card" | "alerts-only";
}

export function AntigravityResources({ mode = "full" }: AntigravityResourcesProps = {}) {
  const { t } = useTranslation();
  const [data, setData] = useState<AntigravityResourcesPayload>(EMPTY_DATA);
  const [loaded, setLoaded] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [deploymentNotices, setDeploymentNotices] = useState<string[]>([]);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [mcp, setMcp] = useState<AntigravityMcpFile | null>(null);
  const [mcpError, setMcpError] = useState<string | null>(null);
  const [mcpBusy, setMcpBusy] = useState(false);
  const [showAdd, setShowAdd] = useState(false);
  const [compactMcpOpen, setCompactMcpOpen] = useState(false);
  const [compactExternalOpen, setCompactExternalOpen] = useState(false);
  const [draft, setDraft] = useState({ name: "", command: "", args: "", serverUrl: "" });
  const [projects, setProjects] = useState<AntigravityProject[]>([]);
  const [projectError, setProjectError] = useState<string | null>(null);
  const [selectedProjectId, setSelectedProjectId] = useState("");
  const selectedProjectRef = useRef("");
  const [projectBusy, setProjectBusy] = useState(false);
  const [confirmAssign, setConfirmAssign] = useState<{
    source: AntigravitySource;
    scope: AntigravityScope;
  } | null>(null);
  const [editMcp, setEditMcp] = useState<{
    name: string;
    revision: AntigravityMcpFile["revision"];
    initial: McpDraft;
    draft: McpDraft;
  } | null>(null);
  const [mcpEditError, setMcpEditError] = useState<string | null>(null);
  const [mcpEditStale, setMcpEditStale] = useState(false);
  const [cleanupWarnings, setCleanupWarnings] = useState<CleanupWarningInfo[]>([]);
  const manualRecoveries = useAntigravityMcpRecoveries();
  const recoveryReadFailed = useAntigravityMcpRecoveryReadFailed();
  const recoveryEpoch = useAntigravityMcpRecoveryEpoch();
  const hasManualRecovery = manualRecoveries.length > 0 || recoveryReadFailed;
  const loadSeqRef = useRef(0);
  const checkSeqRef = useRef(0);
  const mcpLoadSeqRef = useRef(0);

  const loadResourcesWithSeq = useCallback(
    async (projectId: string, seq: number) => {
      try {
        const raw = await listAntigravityResources(projectId || undefined);
        if (seq !== loadSeqRef.current) return; // 旧请求晚到不得覆盖新项目/新刷新
        const next: AntigravityResourcesPayload =
          raw && typeof raw === "object" && !Array.isArray(raw)
            ? {
                ...raw,
                sources: Array.isArray(raw.sources) ? raw.sources : [],
              }
            : EMPTY_DATA;
        setData(next);
        setLoaded(true);
        setLoadError(null);
      } catch (e) {
        if (seq !== loadSeqRef.current) return;
        setLoadError(formatInvokeError(e, t));
      }
    },
    [t]
  );

  const loadResources = useCallback(
    async (projectId = selectedProjectRef.current) => {
      const seq = ++loadSeqRef.current;
      await loadResourcesWithSeq(projectId, seq);
    },
    [loadResourcesWithSeq]
  );

  const loadMcp = useCallback(async () => {
    const seq = ++mcpLoadSeqRef.current;
    try {
      const raw = await listAntigravityMcp();
      if (seq !== mcpLoadSeqRef.current) return;
      const next: AntigravityMcpFile =
        raw && typeof raw === "object" && !Array.isArray(raw)
          ? {
              servers:
                raw.servers && typeof raw.servers === "object" && !Array.isArray(raw.servers)
                  ? raw.servers
                  : {},
              revision: raw.revision ?? { pathKind: "global", sha256: "", exists: false },
              lockedByPreset: !!raw.lockedByPreset,
            }
          : EMPTY_MCP;
      setMcp(next);
      setMcpError(null);
      if (Array.isArray(raw?.manualRecoveries)) {
        setAntigravityMcpRecoveriesFromBackend(raw.manualRecoveries, false);
      }
      try {
        const persistedWarnings = await listAntigravityCleanupWarnings();
        if (seq === mcpLoadSeqRef.current && Array.isArray(persistedWarnings)) {
          setCleanupWarnings((prev) => mergeCleanupWarnings(prev, persistedWarnings));
        }
      } catch {
        // 忽略可选清理告警读取异常
      }
    } catch (e) {
      if (seq !== mcpLoadSeqRef.current) return;
      setMcpError(formatInvokeError(e, t));
    }
  }, [t]);

  const loadProjects = useCallback(async () => {
    try {
      const list = await listAntigravityProjects();
      setProjects(Array.isArray(list) ? list : []);
      setProjectError(null);
    } catch (e) {
      setProjectError(formatInvokeError(e, t));
    }
  }, [t]);

  const refreshAll = useCallback(
    async (projectId = selectedProjectRef.current) => {
      // 项目资源链序号与部署检查链序号分离：切换项目只取消旧项目资源结果，
      // 不取消部署检查完成后对全局 MCP 的正式状态回读；更新的检查链才可覆盖结果。
      const seq = ++loadSeqRef.current;
      const checkSeq = ++checkSeqRef.current;
      try {
        const notices = await checkAntigravityDeployments();
        if (checkSeq !== checkSeqRef.current) return;
        setDeploymentNotices(Array.isArray(notices) ? notices : []);
      } catch (e) {
        if (checkSeq !== checkSeqRef.current) return;
        setDeploymentNotices([formatInvokeError(e, t)]);
      }
      // 部署检查可能完成未完成事务恢复（含 MCP 文件恢复），必须在检查结束后再读正式 MCP 状态。
      const mcpLoad = loadMcp();
      if (seq !== loadSeqRef.current) {
        await mcpLoad;
        return;
      }
      await Promise.all([loadResourcesWithSeq(projectId, seq), mcpLoad]);
    },
    [loadResourcesWithSeq, loadMcp, t]
  );

  useEffect(() => {
    void refreshAll("");
    if (mode !== "alerts-only") {
      void loadProjects();
    }
    void refreshAntigravityMcpRecoveries();
  }, [refreshAll, loadProjects, mode]);

  useEffect(() => {
    if (recoveryEpoch === 0) return;
    if (editMcp) {
      setMcpEditStale(true);
    }
    void loadMcp();
  }, [recoveryEpoch, loadMcp]); // eslint-disable-line react-hooks/exhaustive-deps

  useEffect(() => {
    const handler = () => {
      void refreshAll();
      void refreshAntigravityMcpRecoveries();
    };
    window.addEventListener(ANTIGRAVITY_CHANGED_EVENT, handler);
    return () => window.removeEventListener(ANTIGRAVITY_CHANGED_EVENT, handler);
  }, [refreshAll]);

  const runSkill = async (
    source: AntigravitySource,
    action: "import" | "assign" | "sync" | "disable",
    scope?: AntigravityScope
  ) => {
    if (busyId !== null) return;
    setBusyId(source.id + action);
    try {
      let report: Awaited<ReturnType<typeof changeAntigravitySkill>> | undefined;
      if (action === "import") {
        report = await changeAntigravitySkill({ op: "import", id: source.id });
      } else if (action === "assign" && scope) {
        report = await changeAntigravitySkill({
          op: "assign",
          id: source.id,
          revision: source.revision,
          scope,
        });
      } else if (action === "sync") {
        report = await changeAntigravitySkill({
          op: "sync",
          id: source.id,
          revision: source.revision,
        });
      } else if (action === "disable") {
        report = await changeAntigravitySkill({
          op: "disable",
          id: source.id,
          revision: source.revision,
        });
      }
      if (report?.cleanupWarnings?.length) {
        setCleanupWarnings((prev) => mergeCleanupWarnings(prev, report.cleanupWarnings ?? []));
      }
      if (report?.issues?.length) {
        toast.warning(t("resources.antigravity.syncIssues"), {
          description: report.issues
            .map((i) => `${i.extensionId}: ${formatInvokeError(`${i.code}: ${i.message}`, t)}`)
            .join("\n"),
        });
      } else {
        toast.success(t("resources.antigravity.actionDone"));
      }
      await refreshAll();
      notifyAntigravityChanged();
    } catch (e) {
      toast.error(formatInvokeError(e, t));
      await refreshAll();
    } finally {
      setBusyId(null);
    }
  };

  const confirmAssignNow = async () => {
    if (!confirmAssign || busyId !== null) return;
    const { source, scope } = confirmAssign;
    await runSkill(source, "assign", scope);
    setConfirmAssign(null);
  };

  const confirmManualRecoveryChecked = async (
    reviewedRecoveries: AntigravityMcpManualRecoveryInfo[] = manualRecoveries
  ) => {
    setMcpBusy(true);
    try {
      const seq = ++mcpLoadSeqRef.current;
      const nextMcp = await confirmAndClearAntigravityMcpRecoveries(
        mcp?.revision?.sha256,
        reviewedRecoveries
      );
      if (seq === mcpLoadSeqRef.current) {
        setMcp(nextMcp);
        setMcpError(null);
        if (editMcp) {
          setMcpEditStale(true);
        }
      }
    } catch (e) {
      toast.error(formatInvokeError(e, t));
      await refreshAntigravityMcpRecoveries();
      await loadMcp();
    } finally {
      setMcpBusy(false);
    }
  };

  const runMcp = async (op: Parameters<typeof changeAntigravityMcp>[0]): Promise<boolean> => {
    if (!mcp || hasManualRecovery) return false;
    setMcpBusy(true);
    try {
      await changeAntigravityMcp(op, mcp.revision);
      toast.success(t("resources.antigravity.actionDone"));
      await refreshAll();
      notifyAntigravityChanged();
      return true;
    } catch (e) {
      const recoveries = extractAllAntigravityMcpManualRecoveries(e);
      if (recoveries.length > 0) {
        addAntigravityMcpRecoveries(recoveries);
        toast.error(t("errors.antigravityMcpManualRecovery"));
      } else {
        toast.error(formatInvokeError(e, t));
      }
      await refreshAll();
      return false;
    } finally {
      setMcpBusy(false);
    }
  };

  const saveMcpEdit = async () => {
    if (!editMcp || mcpBusy || mcpEditStale || hasManualRecovery) return;
    const result = buildMcpPatch(editMcp.initial, editMcp.draft);
    if (result === "redacted") {
      setMcpEditError(t("resources.antigravity.redactedWriteback"));
      return;
    }
    if ("errorLine" in result) {
      setMcpEditError(t("resources.antigravity.invalidKeyValueLine", { line: result.errorLine }));
      return;
    }
    if (Object.keys(result).length === 0) {
      setEditMcp(null);
      setMcpEditError(null);
      setMcpEditStale(false);
      return;
    }
    setMcpBusy(true);
    setMcpEditError(null);
    try {
      // 使用打开编辑时的原始 revision；其他刷新不会隐式改变提交基准。
      await changeAntigravityMcp(
        { op: "edit", name: editMcp.name, patch: result },
        editMcp.revision
      );
      toast.success(t("resources.antigravity.actionDone"));
      setEditMcp(null);
      setMcpEditStale(false);
      await refreshAll();
      notifyAntigravityChanged();
    } catch (e) {
      const raw = typeof e === "string" ? e : String(e);
      const recoveries = extractAllAntigravityMcpManualRecoveries(raw);
      if (recoveries.length > 0) {
        addAntigravityMcpRecoveries(recoveries);
        setMcpEditStale(false);
        setMcpEditError(t("errors.antigravityMcpManualRecovery"));
      } else {
        const stale = hasErrorCode(raw, "ANTIGRAVITY_MCP_STALE_REVISION");
        setMcpEditError(formatInvokeError(e, t));
        setMcpEditStale(stale);
      }
      // 冲突时刷新最新配置供核对，但保留当前草稿与原始打开 revision。
      await loadMcp();
    } finally {
      setMcpBusy(false);
    }
  };

  const rebaseMcpEdit = () => {
    if (!editMcp || !mcp || !mcp.servers[editMcp.name] || hasManualRecovery) return;
    const latest = toMcpDraft(mcp.servers[editMcp.name]);
    setEditMcp((prev) => {
      if (!prev) return prev;
      const draft = { ...prev.draft };
      for (const field of Object.keys(draft) as (keyof McpDraft)[]) {
        draft[field] = mergeDraftField(field, prev.initial, prev.draft, latest);
      }
      return { name: prev.name, revision: mcp.revision, initial: latest, draft };
    });
    setMcpEditStale(false);
    setMcpEditError(null);
  };

  const chooseProject = async () => {
    try {
      setProjectBusy(true);
      const rec = await selectAntigravityProject();
      if (!rec) return;
      setProjects((prev) => [rec, ...prev.filter((p) => p.id !== rec.id)]);
      selectedProjectRef.current = rec.id;
      setSelectedProjectId(rec.id);
      setProjectError(null);
      await loadResources(rec.id);
    } catch (e) {
      toast.error(formatInvokeError(e, t));
      await refreshAntigravityMcpRecoveries();
      await loadMcp();
    } finally {
      setProjectBusy(false);
    }
  };

  const byKind = useMemo(() => {
    const list = Array.isArray(data.sources) ? data.sources : [];
    const repoSkillNames = new Set(
      list.filter((s) => s.kind === "skill" && s.origin === "repo").map((s) => s.name)
    );
    const deduped = list.filter((s) => {
      if (s.kind === "skill" && s.origin !== "repo" && s.managed && repoSkillNames.has(s.name)) {
        return false;
      }
      return true;
    });
    return {
      skills: deduped.filter((s) => s.kind === "skill"),
      mcps: deduped.filter((s) => s.kind === "mcp"),
      readOnly: deduped.filter((s) => s.kind !== "skill" && s.kind !== "mcp"),
      repoSkillNames,
    };
  }, [data.sources]);

  const canSkillWrite = !!data.skillWrite;
  const mcpPresetLocked = !!mcp?.lockedByPreset;
  const canMcpWrite = !!data.mcpWrite && !mcpPresetLocked && !hasManualRecovery;
  const anyBusy = busyId !== null || mcpBusy || projectBusy;
  const mcpList = Object.entries(mcp?.servers ?? {});
  const latestEditServer = editMcp ? mcp?.servers[editMcp.name] : undefined;

  const addMcp = async () => {
    if (hasManualRecovery) return;
    const name = draft.name.trim();
    if (!name) return;
    const server: Record<string, unknown> = {};
    if (draft.serverUrl.trim()) {
      server.serverUrl = draft.serverUrl.trim();
    } else {
      if (!draft.command.trim()) return;
      server.command = draft.command.trim();
      // 一行一个参数，保留参数内空格与空参数边界
      server.args = parseArgsDraft(draft.args);
    }
    const ok = await runMcp({ op: "create", name, server });
    if (ok) {
      setDraft({ name: "", command: "", args: "", serverUrl: "" });
      setShowAdd(false);
    }
  };

  if (mode === "alerts-only") {
    if (cleanupWarnings.length === 0 && manualRecoveries.length === 0) {
      return null;
    }
    return (
      <div className="mt-3 space-y-2" data-testid="antigravity-alerts-only">
        <AntigravityCleanupWarningsBanner
          warnings={cleanupWarnings}
          onDismiss={() => {
            const keys = cleanupWarnings.map(cleanupWarningKey);
            setCleanupWarnings([]);
            void dismissAntigravityCleanupWarnings(keys).catch(() => {});
          }}
        />
        <AntigravityManualRecoveryBanner
          recoveries={manualRecoveries}
          busy={mcpBusy}
          onConfirmChecked={(reviewed) => void confirmManualRecoveryChecked(reviewed)}
        />
      </div>
    );
  }

  if (!loaded && loadError) {
    return (
      <div className="rounded border border-red-500/30 p-3 text-xs text-red-600">
        {loadError}
        <Button
          size="sm"
          variant="ghost"
          className="ml-2 h-5 text-[10px]"
          onClick={() => void loadResources()}
        >
          {t("common.retry")}
        </Button>
      </div>
    );
  }
  if (!loaded) {
    return <div className="text-muted-foreground p-3 text-xs">{t("common.loading")}</div>;
  }

  const scopeLabel = (scope: AntigravityScope | null | undefined) =>
    scope === "shared"
      ? t("resources.antigravity.sharedScope")
      : scope === "cliOnly"
        ? t("resources.antigravity.cliOnlyScope")
        : t("resources.antigravity.unscoped");
  const hostLabel = (scope: AntigravityScope) =>
    scope === "shared"
      ? t("resources.antigravity.affectedBoth")
      : t("resources.antigravity.affectedCliOnly");
  const affectedHostsText = (source: AntigravitySource, targetScope: AntigravityScope) => {
    if (source.managed && source.scope && source.scope !== targetScope) {
      if (source.scope === "shared" && targetScope === "cliOnly") {
        return t("resources.antigravity.migrateAffectedSharedToCli");
      }
      if (source.scope === "cliOnly" && targetScope === "shared") {
        return t("resources.antigravity.migrateAffectedCliToShared");
      }
    }
    return hostLabel(targetScope);
  };

  const mcpFieldLabel = (key: keyof McpDraft) => {
    switch (key) {
      case "command":
        return t("mcp.commandLabel");
      case "args":
        return t("resources.antigravity.mcpArgsLines");
      case "cwd":
        return t("resources.antigravity.mcpCwd");
      case "serverUrl":
        return t("resources.antigravity.mcpServerUrl");
      case "url":
        return t("resources.antigravity.mcpUrl");
      case "env":
        return t("resources.antigravity.mcpEnvLines");
      case "headers":
        return t("resources.antigravity.mcpHeaderLines");
    }
  };
  const latestDraft = latestEditServer ? toMcpDraft(latestEditServer) : null;
  const externalChanged =
    editMcp && latestDraft ? changedFieldKeys(editMcp.initial, latestDraft) : [];
  const draftChanged = editMcp ? changedFieldKeys(editMcp.initial, editMcp.draft) : [];
  const overlapFields = externalChanged.filter((f) => draftChanged.includes(f));
  const uncertainFields =
    editMcp && latestDraft
      ? REDACTED_FIELDS.filter(
          (f) =>
            fieldContainsPlaceholder(editMcp.initial, f) || fieldContainsPlaceholder(latestDraft, f)
        )
      : [];

  const renderEditForm = (name: string) => (
    <div className="mt-1 space-y-1 rounded border p-2">
      {mcpEditStale && (
        <p className="text-destructive text-[11px]">
          {latestEditServer && editMcp
            ? t("resources.antigravity.revisionRefreshed", {
                fields: externalChanged.map(mcpFieldLabel).join(", ") || "-",
                draftFields: draftChanged.map(mcpFieldLabel).join(", ") || "-",
                overlap: overlapFields.map(mcpFieldLabel).join(", ") || "-",
              })
            : t("resources.antigravity.serverRemoved")}
        </p>
      )}
      {mcpEditStale && latestEditServer && uncertainFields.length > 0 && (
        <p className="text-muted-foreground text-[11px]">
          {t("resources.antigravity.uncertainFields", {
            fields: uncertainFields.map(mcpFieldLabel).join(", "),
          })}
        </p>
      )}
      {mcpEditStale && latestEditServer && (
        <Button
          size="sm"
          variant="outline"
          className="h-6 text-[10px]"
          disabled={mcpBusy}
          onClick={rebaseMcpEdit}
        >
          {overlapFields.length > 0
            ? t("resources.antigravity.rebaseWithConflicts")
            : t("resources.antigravity.rebaseAfterReview")}
        </Button>
      )}
      {mcpEditError && <p className="text-destructive text-[11px]">{mcpEditError}</p>}
      {editMcp?.name === name && (
        <>
          {(
            [
              ["command", t("mcp.commandLabel")],
              ["args", t("resources.antigravity.mcpArgsLines")],
              ["cwd", t("resources.antigravity.mcpCwd")],
              ["serverUrl", t("resources.antigravity.mcpServerUrl")],
              ["url", t("resources.antigravity.mcpUrl")],
            ] as const
          ).map(([field, label]) =>
            field === "args" ? (
              <textarea
                key={field}
                className="min-h-14 w-full rounded border px-2 py-1 text-xs"
                placeholder={label}
                aria-label={label}
                value={editMcp.draft[field]}
                onChange={(e) => {
                  const value = e.currentTarget.value;
                  setEditMcp((prev) =>
                    prev ? { ...prev, draft: { ...prev.draft, [field]: value } } : prev
                  );
                }}
              />
            ) : (
              <input
                key={field}
                className="h-7 w-full rounded border px-2 text-xs"
                placeholder={label}
                aria-label={label}
                value={editMcp.draft[field]}
                onChange={(e) => {
                  const value = e.currentTarget.value;
                  setEditMcp((prev) =>
                    prev ? { ...prev, draft: { ...prev.draft, [field]: value } } : prev
                  );
                }}
              />
            )
          )}
          <textarea
            className="min-h-14 w-full rounded border px-2 py-1 text-xs"
            placeholder={t("resources.antigravity.mcpEnvLines")}
            aria-label={t("resources.antigravity.mcpEnvLines")}
            value={editMcp.draft.env}
            onChange={(e) => {
              const value = e.currentTarget.value;
              setEditMcp((prev) =>
                prev ? { ...prev, draft: { ...prev.draft, env: value } } : prev
              );
            }}
          />
          <textarea
            className="min-h-14 w-full rounded border px-2 py-1 text-xs"
            placeholder={t("resources.antigravity.mcpHeaderLines")}
            aria-label={t("resources.antigravity.mcpHeaderLines")}
            value={editMcp.draft.headers}
            onChange={(e) => {
              const value = e.currentTarget.value;
              setEditMcp((prev) =>
                prev ? { ...prev, draft: { ...prev.draft, headers: value } } : prev
              );
            }}
          />
          <div className="flex justify-end gap-1">
            <Button
              size="sm"
              variant="outline"
              className="h-6 text-[10px]"
              disabled={mcpBusy}
              onClick={() => {
                setEditMcp(null);
                setMcpEditError(null);
                setMcpEditStale(false);
              }}
            >
              {t("common.cancel")}
            </Button>
            <Button
              size="sm"
              className="h-6 text-[10px]"
              disabled={!canMcpWrite || mcpBusy || mcpEditStale}
              onClick={() => void saveMcpEdit()}
            >
              {t("common.save")}
            </Button>
          </div>
        </>
      )}
    </div>
  );

  const renderSkillRow = (s: AntigravitySource) => {
    const bothConflict = s.externalModified && s.pendingSync;
    const isPluginSkill = s.origin.startsWith("plugin:");
    const alreadyInRepo = s.origin !== "repo" && !s.managed && byKind.repoSkillNames.has(s.name);
    const originPaths = s.origins
      ?.map((o) => o.path)
      .filter(Boolean)
      .join("\n");
    const firstOriginPath = s.origins?.find((o) => o.path)?.path;
    return (
      <div
        key={s.id}
        className="flex flex-wrap items-center gap-1 rounded border px-2 py-1.5 text-xs"
      >
        <span className="font-medium">{s.name}</span>
        <span className="bg-muted rounded px-1 text-[10px]" title={originPaths || s.origin}>
          {s.origin}
        </span>
        {s.origin !== "repo" && firstOriginPath && (
          <span
            className="text-muted-foreground max-w-[220px] truncate text-[10px]"
            title={originPaths || firstOriginPath}
          >
            {firstOriginPath}
          </span>
        )}
        <span className="text-muted-foreground text-[10px]">{scopeLabel(s.scope)}</span>
        {s.managed && (
          <span className="rounded bg-emerald-500/10 px-1 text-[10px] text-emerald-700">
            {t("resources.antigravity.managed")}
          </span>
        )}
        {s.conflict && (
          <span className="rounded bg-red-500/10 px-1 text-[10px] text-red-600">
            {bothConflict
              ? t("resources.antigravity.bothConflict")
              : t("resources.antigravity.conflict")}
          </span>
        )}
        {s.externalModified && (
          <span
            className="rounded bg-red-500/10 px-1 text-[10px] text-red-600"
            title={t("resources.antigravity.externalModifiedHint")}
          >
            {t("resources.antigravity.externalModified")}
          </span>
        )}
        {s.pendingSync && (
          <span className="rounded bg-amber-500/10 px-1 text-[10px] text-amber-700">
            {t("resources.antigravity.pendingSync")}
          </span>
        )}
        {s.deployMissing && (
          <span className="rounded bg-orange-500/10 px-1 text-[10px] text-orange-700">
            {t("resources.antigravity.deployMissing")}
          </span>
        )}
        {s.sourceMissing && (
          <span className="rounded bg-red-500/10 px-1 text-[10px] text-red-600">
            {t("resources.antigravity.sourceMissing")}
          </span>
        )}
        {s.sourceUnreadable && (
          <span className="rounded bg-red-500/10 px-1 text-[10px] text-red-600">
            {t("resources.antigravity.sourceUnreadable")}
          </span>
        )}
        {s.reloadRequired && (
          <span className="rounded bg-blue-500/10 px-1 text-[10px] text-blue-700">
            {t("resources.antigravity.reloadRequired")}
          </span>
        )}
        <span className="ml-auto flex items-center gap-1">
          {s.externalModified && (
            <Button
              size="sm"
              variant="ghost"
              className="h-5 px-1 text-[10px]"
              disabled={anyBusy}
              onClick={() => void loadResources()}
            >
              {t("resources.antigravity.recheck")}
            </Button>
          )}
          {s.origin !== "repo" && !s.managed && isPluginSkill && (
            <span className="text-muted-foreground text-[10px]">
              {t("resources.antigravity.readOnly")}
            </span>
          )}
          {s.origin !== "repo" && !s.managed && !isPluginSkill && alreadyInRepo && (
            <span className="rounded bg-emerald-500/10 px-1 text-[10px] text-emerald-700">
              {t("resources.inRepo")}
            </span>
          )}
          {s.origin !== "repo" && !s.managed && !isPluginSkill && !alreadyInRepo && (
            <Button
              size="sm"
              variant="ghost"
              className="h-5 px-1 text-[10px]"
              disabled={!canSkillWrite || anyBusy}
              onClick={() => void runSkill(s, "import")}
            >
              {t("common.import")}
            </Button>
          )}
          {s.managed && s.origin === "repo" && !s.externalModified && canSkillWrite && (
            <>
              <Button
                size="sm"
                variant="ghost"
                className="h-5 px-1 text-[10px]"
                disabled={!canSkillWrite || anyBusy || s.sourceMissing || s.sourceUnreadable}
                onClick={() => void runSkill(s, "sync")}
              >
                {t("resources.antigravity.sync")}
              </Button>
              <Button
                size="sm"
                variant="ghost"
                className="h-5 px-1 text-[10px]"
                disabled={!canSkillWrite || anyBusy}
                onClick={() => void runSkill(s, "disable")}
              >
                {t("resources.antigravity.disable")}
              </Button>
            </>
          )}
          {s.origin === "repo" &&
            !s.sourceMissing &&
            !s.sourceUnreadable &&
            !s.deployMissing &&
            !s.externalModified &&
            !s.conflict && (
              <ScopePicker
                canWrite={canSkillWrite && !anyBusy}
                onChoose={(scope) => setConfirmAssign({ source: s, scope })}
              />
            )}
        </span>
        <div className="text-muted-foreground w-full text-[10px]">
          {s.externalModified && t("resources.antigravity.externalModifiedHint")}
        </div>
      </div>
    );
  };

  const mcpSectionJSX = (
    <section className="mb-3">
      <h4 className="mb-1 text-xs font-medium">
        {t("resources.antigravity.mcpSection", { n: mcpList.length })}
      </h4>
      {mcpPresetLocked && (
        <p className="mb-1.5 rounded border border-amber-500/30 bg-amber-500/5 px-2 py-1 text-[11px] text-amber-700 dark:text-amber-400">
          {t("resources.antigravity.mcpPresetLockedHint")}
        </p>
      )}
      <AntigravityCleanupWarningsBanner
        warnings={cleanupWarnings}
        onDismiss={() => {
          const keys = cleanupWarnings.map(cleanupWarningKey);
          setCleanupWarnings([]);
          void dismissAntigravityCleanupWarnings(keys).catch(() => {});
        }}
      />
      <AntigravityManualRecoveryBanner
        recoveries={manualRecoveries}
        busy={mcpBusy}
        onConfirmChecked={(reviewed) => void confirmManualRecoveryChecked(reviewed)}
      />
      {mcpError ? (
        <p className="text-xs text-red-600">{mcpError}</p>
      ) : mcpList.length === 0 ? (
        <p className="text-muted-foreground text-[11px]">{t("resources.antigravity.noMcp")}</p>
      ) : (
        <div className="space-y-1">
          {mcpList.map(([name, server]) => (
            <div key={name}>
              <McpRow
                name={name}
                server={server}
                canWrite={canMcpWrite}
                busy={mcpBusy}
                onEdit={() => {
                  if (!mcp) return;
                  const initial = toMcpDraft(server);
                  setEditMcp({
                    name,
                    revision: mcp.revision,
                    initial,
                    draft: initial,
                  });
                  setMcpEditError(null);
                  setMcpEditStale(false);
                }}
                onOp={(op) => {
                  void runMcp(op);
                }}
              />
              {editMcp?.name === name && renderEditForm(name)}
            </div>
          ))}
        </div>
      )}
      {editMcp && !mcpList.some(([name]) => name === editMcp.name) && (
        <div className="mt-1 rounded border border-amber-500/30 p-2">
          <p className="text-xs font-medium">{editMcp.name}</p>
          {renderEditForm(editMcp.name)}
        </div>
      )}
      <div className="mt-2">
        {showAdd ? (
          <div className="space-y-1 rounded border p-2">
            <input
              className="h-7 w-full rounded border px-2 text-xs"
              placeholder={t("mcp.nameLabel")}
              value={draft.name}
              onChange={(e) => setDraft((d) => ({ ...d, name: e.currentTarget.value }))}
            />
            <input
              className="h-7 w-full rounded border px-2 text-xs"
              placeholder={t("resources.antigravity.mcpServerUrl")}
              value={draft.serverUrl}
              onChange={(e) => setDraft((d) => ({ ...d, serverUrl: e.currentTarget.value }))}
            />
            <input
              className="h-7 w-full rounded border px-2 text-xs"
              placeholder={t("mcp.commandLabel")}
              value={draft.command}
              onChange={(e) => setDraft((d) => ({ ...d, command: e.currentTarget.value }))}
            />
            <textarea
              className="min-h-14 w-full rounded border px-2 py-1 text-xs"
              placeholder={t("resources.antigravity.mcpArgsAddLines")}
              aria-label={t("resources.antigravity.mcpArgsAddLines")}
              value={draft.args}
              onChange={(e) => {
                const value = e.currentTarget.value;
                setDraft((d) => ({ ...d, args: value }));
              }}
            />
            <div className="flex justify-end gap-1">
              <Button
                size="sm"
                variant="outline"
                className="h-6 text-[10px]"
                disabled={mcpBusy}
                onClick={() => setShowAdd(false)}
              >
                {t("common.cancel")}
              </Button>
              <Button
                size="sm"
                className="h-6 text-[10px]"
                disabled={!canMcpWrite || mcpBusy}
                onClick={() => void addMcp()}
              >
                {t("common.confirm")}
              </Button>
            </div>
          </div>
        ) : (
          <Button
            size="sm"
            variant="outline"
            className="h-6 text-[10px]"
            disabled={!canMcpWrite || mcpBusy}
            onClick={() => setShowAdd(true)}
          >
            {t("resources.antigravity.addMcp")}
          </Button>
        )}
      </div>
    </section>
  );

  const projectSelectorJSX = (
    <div className="mb-2 flex flex-wrap items-center gap-2 text-xs">
      <label className="text-muted-foreground text-[11px]">
        {t("resources.antigravity.projectSource")}
      </label>
      <select
        className="h-6 rounded border px-1.5 text-[11px]"
        value={selectedProjectId}
        onChange={(e) => {
          const id = e.currentTarget.value;
          selectedProjectRef.current = id;
          setSelectedProjectId(id);
          void loadResources(id);
        }}
        aria-label={t("resources.antigravity.projectSource")}
      >
        <option value="">{t("resources.antigravity.globalOnly")}</option>
        {projects.map((p) => (
          <option key={p.id} value={p.id}>
            {p.name}
          </option>
        ))}
      </select>
      <Button
        size="sm"
        variant="outline"
        className="h-6 text-[10px]"
        disabled={projectBusy}
        onClick={() => void chooseProject()}
      >
        {t("resources.antigravity.chooseProject")}
      </Button>
      {projectError && <span className="text-[11px] text-red-600">{projectError}</span>}
    </div>
  );

  const readOnlySectionJSX = (
    <section>
      <h4 className="mb-1 text-xs font-medium">
        {t("resources.antigravity.otherSection", { n: byKind.readOnly.length })}
      </h4>
      {byKind.readOnly.length === 0 ? (
        <p className="text-muted-foreground text-[11px]">
          {t("resources.antigravity.otherReadonly")}
        </p>
      ) : (
        <div className="space-y-1">
          {byKind.readOnly.map((s) => (
            <div key={s.id} className="flex items-center gap-1 rounded border px-2 py-1 text-xs">
              <span className="bg-muted rounded px-1 text-[10px]">{s.kind}</span>
              <span>{s.name}</span>
              <span className="text-muted-foreground text-[10px]">{s.origin}</span>
              <span className="text-muted-foreground ml-auto text-[10px]">
                {t("resources.antigravity.readOnly")}
              </span>
            </div>
          ))}
        </div>
      )}
    </section>
  );

  if (mode === "mcp-only") {
    return (
      <div className="space-y-3" data-testid="antigravity-mcp-panel">
        {mcpSectionJSX}
      </div>
    );
  }

  if (mode === "external-only") {
    const externalSkills = byKind.skills.filter((s) => s.origin !== "repo");
    return (
      <div className="space-y-3" data-testid="antigravity-external-panel">
        {projectSelectorJSX}
        <section>
          <h4 className="mb-1 text-xs font-medium">
            {t("resources.antigravity.skillsSection", { n: externalSkills.length })}
          </h4>
          {externalSkills.length === 0 ? (
            <p className="text-muted-foreground text-[11px]">
              {t("resources.antigravity.noSkills")}
            </p>
          ) : (
            <div className="space-y-1">{externalSkills.map(renderSkillRow)}</div>
          )}
        </section>
        {readOnlySectionJSX}
      </div>
    );
  }

  if (mode === "compact-card") {
    const managedCount = byKind.skills.filter((s) => s.managed).length;
    const issueCount = byKind.skills.filter(
      (s) => s.externalModified || s.conflict || s.deployMissing || s.pendingSync
    ).length;
    const externalCount =
      byKind.skills.filter((s) => s.origin !== "repo" && !s.managed).length +
      byKind.readOnly.length;
    return (
      <div className="rounded-lg border p-3" data-testid="antigravity-compact-card">
        <div className="mb-2 flex flex-wrap items-center gap-2">
          <ToolIcon toolId="antigravity" size={16} />
          <span className="text-sm font-semibold">Antigravity</span>
          <span className="bg-muted rounded px-1.5 py-0.5 text-[10px]">
            App:{" "}
            {data.appInstalled
              ? t("resources.antigravity.installed")
              : t("resources.antigravity.notInstalled")}
          </span>
          <span className="bg-muted rounded px-1.5 py-0.5 text-[10px]">
            CLI:{" "}
            {data.cliInstalled
              ? t("resources.antigravity.installed")
              : t("resources.antigravity.notInstalled")}
          </span>
          <div className="ml-auto flex flex-wrap items-center gap-1.5">
            <Button
              size="sm"
              variant="outline"
              className="h-6 text-[10px]"
              data-testid="ag-compact-mcp-btn"
              onClick={() => setCompactMcpOpen(true)}
            >
              {t("resources.antigravity.mcpSection", { n: mcpList.length })}
            </Button>
            <Button
              size="sm"
              variant="outline"
              className="h-6 text-[10px]"
              data-testid="ag-compact-external-btn"
              onClick={() => setCompactExternalOpen(true)}
            >
              {t("resources.antigravity.externalSourcesAndProjects", { n: externalCount })}
            </Button>
            <Button
              size="sm"
              variant="ghost"
              className="h-6 text-[10px]"
              disabled={anyBusy}
              onClick={() => void refreshAll()}
            >
              {t("common.refresh")}
            </Button>
          </div>
        </div>

        <div className="text-muted-foreground flex flex-wrap items-center gap-2 text-xs">
          <span>{t("resources.antigravity.managedSkillsSummary", { n: managedCount })}</span>
          {issueCount > 0 && (
            <span className="rounded bg-red-500/10 px-1.5 py-0.5 text-[10px] text-red-600">
              {t("resources.antigravity.issueSkillsSummary", { n: issueCount })}
            </span>
          )}
          <span className="text-[11px]">{t("resources.antigravity.matrixSkillHint")}</span>
        </div>

        {(cleanupWarnings.length > 0 || manualRecoveries.length > 0) && (
          <div className="mt-2 space-y-2">
            <AntigravityCleanupWarningsBanner
              warnings={cleanupWarnings}
              onDismiss={() => {
                const keys = cleanupWarnings.map(cleanupWarningKey);
                setCleanupWarnings([]);
                void dismissAntigravityCleanupWarnings(keys).catch(() => {});
              }}
            />
            <AntigravityManualRecoveryBanner
              recoveries={manualRecoveries}
              busy={mcpBusy}
              onConfirmChecked={(reviewed) => void confirmManualRecoveryChecked(reviewed)}
            />
          </div>
        )}

        <Dialog open={compactMcpOpen} onOpenChange={setCompactMcpOpen}>
          <DialogContent
            aria-describedby={undefined}
            className="max-h-[80vh] max-w-2xl overflow-y-auto"
          >
            <DialogHeader>
              <DialogTitle className="text-sm">
                Antigravity · {t("resources.antigravity.manageGlobalMcp")}
              </DialogTitle>
            </DialogHeader>
            <AntigravityResources mode="mcp-only" />
          </DialogContent>
        </Dialog>

        <Dialog open={compactExternalOpen} onOpenChange={setCompactExternalOpen}>
          <DialogContent
            aria-describedby={undefined}
            className="max-h-[80vh] max-w-2xl overflow-y-auto"
          >
            <DialogHeader>
              <DialogTitle className="text-sm">
                Antigravity ·{" "}
                {t("resources.antigravity.externalSourcesAndProjects", { n: externalCount })}
              </DialogTitle>
            </DialogHeader>
            <AntigravityResources mode="external-only" />
          </DialogContent>
        </Dialog>
      </div>
    );
  }

  return (
    <div className="space-y-3" data-testid="antigravity-resources">
      <div className="rounded border p-3">
        <div className="mb-2 flex flex-wrap items-center gap-2">
          <ToolIcon toolId="antigravity" size={18} />
          <h3 className="text-sm font-semibold">Antigravity</h3>
          <span className="bg-muted rounded px-1.5 py-0.5 text-[10px]">
            App:{" "}
            {data.appInstalled
              ? t("resources.antigravity.installed")
              : t("resources.antigravity.notInstalled")}
          </span>
          <span className="bg-muted rounded px-1.5 py-0.5 text-[10px]">
            CLI:{" "}
            {data.cliInstalled
              ? t("resources.antigravity.installed")
              : t("resources.antigravity.notInstalled")}
          </span>
          <Button
            size="sm"
            variant="ghost"
            className="ml-auto h-6 text-[10px]"
            disabled={anyBusy}
            onClick={() => void refreshAll()}
          >
            {t("common.refresh")}
          </Button>
        </div>

        {projectSelectorJSX}

        {deploymentNotices.length > 0 && (
          <div className="mb-2 space-y-0.5 rounded border border-amber-500/30 bg-amber-500/5 p-2 text-[11px] text-amber-800">
            <p className="font-medium">{t("resources.antigravity.deploymentNotices")}</p>
            {deploymentNotices.slice(0, 5).map((msg, i) => (
              <p key={i} className="break-all">
                {msg}
              </p>
            ))}
          </div>
        )}
        {!canSkillWrite && (
          <p className="text-muted-foreground mb-2 rounded bg-amber-500/10 p-2 text-[11px] text-amber-700">
            {t("resources.antigravity.skillWriteDisabledHint")}
          </p>
        )}
        {loadError && <p className="mb-2 text-xs text-red-600">{loadError}</p>}

        <section className="mb-3">
          <h4 className="mb-1 text-xs font-medium">
            {t("resources.antigravity.skillsSection", { n: byKind.skills.length })}
          </h4>
          {byKind.skills.length === 0 ? (
            <p className="text-muted-foreground text-[11px]">
              {t("resources.antigravity.noSkills")}
            </p>
          ) : (
            <div className="space-y-1">{byKind.skills.map(renderSkillRow)}</div>
          )}
        </section>

        {mcpSectionJSX}

        {readOnlySectionJSX}
      </div>

      <Dialog
        open={confirmAssign !== null}
        onOpenChange={(open) => {
          if (!open) setConfirmAssign(null);
        }}
      >
        <DialogContent aria-describedby={undefined} className="max-w-sm">
          <DialogHeader>
            <DialogTitle className="text-sm">
              {confirmAssign?.source.managed
                ? t("resources.antigravity.confirmMigrateTitle")
                : t("resources.antigravity.confirmAssignTitle")}
            </DialogTitle>
          </DialogHeader>
          {confirmAssign && (
            <div className="space-y-1 text-xs">
              <p className="font-medium">{confirmAssign.source.name}</p>
              <p>
                {t("resources.antigravity.currentScope")}: {scopeLabel(confirmAssign.source.scope)}
              </p>
              <p>
                {t("resources.antigravity.targetScope")}: {scopeLabel(confirmAssign.scope)}
              </p>
              <p>
                {t("resources.antigravity.affectedHosts")}:{" "}
                {affectedHostsText(confirmAssign.source, confirmAssign.scope)}
              </p>
              {confirmAssign.source.managed &&
                confirmAssign.source.scope !== confirmAssign.scope && (
                  <p className="text-amber-700">{t("resources.antigravity.migrateHint")}</p>
                )}
            </div>
          )}
          <DialogFooter>
            <Button
              size="sm"
              variant="outline"
              disabled={busyId !== null}
              onClick={() => setConfirmAssign(null)}
            >
              {t("common.cancel")}
            </Button>
            <Button size="sm" disabled={busyId !== null} onClick={() => void confirmAssignNow()}>
              {t("common.confirm")}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </div>
  );
}

function McpRow({
  name,
  server,
  canWrite,
  busy,
  onEdit,
  onOp,
}: {
  name: string;
  server: AntigravityMcpServer;
  canWrite: boolean;
  busy: boolean;
  onEdit: () => void;
  onOp: (op: Parameters<typeof changeAntigravityMcp>[0]) => void;
}) {
  const { t } = useTranslation();
  const disabled = server.disabled === true;
  const valid = server.valid !== false && server.configured !== false;
  return (
    <div className="flex flex-wrap items-center gap-1 rounded border px-2 py-1 text-xs">
      <span className="font-medium">{name}</span>
      <span className="text-muted-foreground text-[10px]">
        {server.transport === "http" || server.serverUrl || server.url ? "HTTP" : "stdio"}
      </span>
      <span
        className={`rounded px-1 text-[10px] ${
          valid ? "bg-emerald-500/10 text-emerald-700" : "bg-red-500/10 text-red-600"
        }`}
      >
        {valid ? t("resources.antigravity.mcpConfigured") : t("resources.antigravity.mcpInvalid")}
      </span>
      <span
        className={`rounded px-1 text-[10px] ${
          disabled ? "bg-amber-500/10 text-amber-700" : "bg-cyan-500/10 text-cyan-700"
        }`}
      >
        {disabled ? t("resources.antigravity.mcpDisabled") : t("resources.antigravity.mcpEnabled")}
      </span>
      <span className="bg-muted text-muted-foreground rounded px-1 text-[10px]">
        {t("resources.antigravity.mcpConnectionUnknown")}
      </span>
      <span className="ml-auto flex gap-1">
        <Button
          size="sm"
          variant="ghost"
          className="h-5 px-1 text-[10px]"
          disabled={!canWrite || busy || !valid}
          onClick={onEdit}
        >
          {t("common.edit")}
        </Button>
        <Button
          size="sm"
          variant="ghost"
          className="h-5 px-1 text-[10px]"
          disabled={!canWrite || busy || !valid}
          onClick={() => onOp(disabled ? { op: "enable", name } : { op: "disable", name })}
        >
          {disabled ? t("resources.antigravity.enable") : t("resources.antigravity.disable")}
        </Button>
        <Button
          size="sm"
          variant="ghost"
          className="h-5 px-1 text-[10px]"
          disabled={!canWrite || busy || !valid}
          onClick={() => onOp({ op: "remove", name })}
        >
          {t("resources.antigravity.remove")}
        </Button>
      </span>
    </div>
  );
}

/** 预览用：不改变已有工具的行为，仅暴露 Antigravity 列表快照辅助测试 */
export async function probeAntigravityDeployments(): Promise<string[]> {
  return await invoke<string[]>("check_antigravity_deployments");
}
