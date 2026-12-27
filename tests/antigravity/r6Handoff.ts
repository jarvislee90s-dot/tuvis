// 仅核对调用方提供的脱敏数据，不读文件，也不产生生产授权。
import { createHash } from "node:crypto";

type Sources = {
  head: string;
  files: Record<string, string>;
  modified: readonly string[];
  untracked: readonly string[];
};
export type Manifest = Sources & {
  sourceHash: string;
  r6Delta?: Record<string, string>;
  resumedDelta?: readonly string[];
};
export type Expected = Sources & { symlinks: readonly string[] };

const digest = /^[0-9a-f]{64}$/;
const text = (v: unknown): v is string => typeof v === "string" && v.trim().length > 0;
function safePath(path: string) {
  return (
    text(path) &&
    !/[\\:]/.test(path) &&
    !Array.from(path).some((c) => c.charCodeAt(0) < 32) &&
    path
      .split("/")
      .every(
        (part) =>
          part &&
          !/[. ]$/.test(part) &&
          !/^\.git$/i.test(part) &&
          !/^(con|prn|aux|nul|com[1-9]|lpt[1-9])(\.|$)/i.test(part)
      )
  );
}
function uniquePaths(paths: readonly string[]) {
  return (
    paths.every(safePath) &&
    new Set(paths.map((p) => p.normalize("NFC").toLowerCase())).size === paths.length
  );
}

// Python json.dumps(sort_keys=True,ensure_ascii=False,separators=(',',':'))，含数字文件名和非 BMP 字符。
function sourceHash(files: Sources["files"]) {
  const keys = Object.keys(files).sort((a, b) => Buffer.compare(Buffer.from(a), Buffer.from(b)));
  const pairs = keys.map((k) => JSON.stringify(k) + ":" + JSON.stringify(files[k]));
  return createHash("sha256")
    .update("{" + pairs.join(",") + "}")
    .digest("hex");
}

export function checkManifest(m: Manifest, expected: Expected): string[] {
  const issues: string[] = [];
  if (!/^[0-9a-f]{40}$/.test(m.head) || m.head !== expected.head) issues.push("head");
  if (!Array.isArray(expected.symlinks) || expected.symlinks.length) issues.push("symlinks");
  if (!m.files || !expected.files || Array.isArray(m.files) || Array.isArray(expected.files))
    return [...issues, "files"];
  const paths = Object.keys(m.files);
  if (!paths.length || !uniquePaths(paths)) issues.push("paths");
  const canonical = new Set(paths.map((p) => p.normalize("NFC").toLowerCase()));
  for (const path of canonical) {
    const parts = path.split("/");
    while (parts.length > 1) {
      parts.pop();
      if (canonical.has(parts.join("/"))) {
        issues.push("file-as-directory");
        break;
      }
    }
  }
  if (sourceHash(m.files) !== m.sourceHash) issues.push("sourceHash");
  for (const p of new Set([...paths, ...Object.keys(expected.files)])) {
    if (!Object.hasOwn(m.files, p)) issues.push("missing:" + p);
    else if (!Object.hasOwn(expected.files, p)) issues.push("extra:" + p);
    else if (!digest.test(m.files[p]) || m.files[p] !== expected.files[p])
      issues.push("mismatch:" + p);
  }
  for (const key of ["modified", "untracked"] as const) {
    const names = m[key];
    if (
      !Array.isArray(names) ||
      !Array.isArray(expected[key]) ||
      !uniquePaths(names) ||
      JSON.stringify([...names].sort()) !== JSON.stringify([...expected[key]].sort())
    )
      issues.push(key);
  }
  if (Array.isArray(m.modified) && Array.isArray(m.untracked)) {
    const tracked = new Set(m.modified);
    if (m.untracked.some((p) => tracked.has(p) || !Object.hasOwn(m.files, p)))
      issues.push("untracked-source");
  }
  if (m.r6Delta !== undefined && (!m.r6Delta || !uniquePaths(Object.keys(m.r6Delta))))
    issues.push("r6Delta");
  if (
    m.resumedDelta !== undefined &&
    (!Array.isArray(m.resumedDelta) || !uniquePaths(m.resumedDelta))
  )
    issues.push("resumedDelta");
  return issues;
}

type Scope = {
  candidate: string;
  platform: "windows" | "macos";
  launch: string;
  host: "cli" | "app";
  channel: "native" | "terminal" | "pre-tool" | "prompt";
  version: string;
  target: string;
  turn: string;
  operation: "send" | "approve" | "reject" | "read";
  build: string;
  action: string;
};
type Observation = {
  scope: Scope;
  phonePaired: boolean;
  userConfirmed: boolean;
  clicks: number;
  siblingDelta?: number;
  otherDelta?: number;
  posts?: number;
  registrations?: number;
  handoffs?: number;
  clients?: number;
  officialInputs?: number;
  answers?: number;
  originalVisible?: boolean;
  phoneReadback?: boolean;
  newSessions?: number;
  clientExited?: boolean;
  forwarded?: boolean;
  formalDecision?: "approve" | "reject";
  hostEffect?: "allowed" | "denied";
  restored?: boolean;
  publicContract?: string;
};
type Review = { reviewer: string; verdict: "pass" | "failed" | "blocked" } | null;
export type Evidence = Omit<Scope, "turn" | "target" | "action"> & {
  turn: string | null;
  target: string | null;
  action: string | null;
  caseId: string;
  decisionIds: readonly string[];
  contractIds: readonly string[];
  taskId: string;
  fixture: "live" | "cross-build" | "isolated" | "browser";
  command: string | null;
  result: "untested" | "blocked" | "failed" | "automation" | "human";
  reason: string;
  artifact: string | null;
  worker: string;
  verifier: string | null;
  specReview: Review;
  qualityReview: Review;
  stage: string;
  observation?: Observation;
  failure?: {
    last: string;
    first: string;
    unverified: string[];
    possiblySubmitted: boolean;
    next: string;
  };
};

const scopeKeys = [
  "candidate",
  "platform",
  "launch",
  "host",
  "channel",
  "version",
  "target",
  "turn",
  "operation",
  "build",
  "action",
] as const satisfies readonly (keyof Scope)[];
function checkLive(row: Evidence): string[] {
  const o = row.observation;
  if (
    row.fixture !== "live" ||
    row.host !== "cli" ||
    !o?.scope ||
    scopeKeys.some((k) => row[k] !== o.scope[k])
  )
    return ["scope"];
  if (
    o.phonePaired !== true ||
    o.userConfirmed !== true ||
    o.clicks !== 1 ||
    o.siblingDelta !== 0 ||
    o.otherDelta !== 0
  )
    return ["phone-or-isolation"];
  if (row.operation === "send") {
    if (
      row.stage !== "G2" ||
      row.channel !== "native" ||
      o.posts !== 1 ||
      o.registrations !== 1 ||
      o.handoffs !== 1 ||
      o.clients !== 1 ||
      o.officialInputs !== 1 ||
      o.answers !== 1 ||
      o.originalVisible !== true ||
      o.phoneReadback !== true ||
      o.newSessions !== 0 ||
      o.clientExited !== true
    )
      return ["delivery"];
  } else if (row.operation === "approve" || row.operation === "reject") {
    const pre = row.channel === "pre-tool" && row.stage === "AP-08";
    const prompt = row.channel === "prompt" && row.stage === "prompt";
    if (
      !(pre || prompt) ||
      o.forwarded !== true ||
      o.formalDecision !== row.operation ||
      o.hostEffect !== (row.operation === "approve" ? "allowed" : "denied") ||
      (prompt && !safePath(o.publicContract ?? "")) ||
      (pre && o.restored !== true)
    )
      return ["decision"];
  } else return ["unsupported-claim"];
  return [];
}

// 失败、阻断和未验允许存档。human 只核对单次实收或单次审批，不能用它声明连续实投、正式发布或自动归因。
export function checkEvidence(row: Evidence, candidate: string): string[] {
  const issues: string[] = [];
  if (!digest.test(candidate) || row.candidate !== candidate) issues.push("candidate");
  if (
    !text(row.caseId) ||
    !text(row.taskId) ||
    !text(row.reason) ||
    !text(row.stage) ||
    !text(row.worker) ||
    !Array.isArray(row.decisionIds) ||
    !row.decisionIds.length ||
    !row.decisionIds.every((d) => /^D(0[1-9]|1\d|2[0-3])$/.test(d)) ||
    !Array.isArray(row.contractIds) ||
    !row.contractIds.length ||
    !row.contractIds.every((c) => /^AC-(0[1-9]|1[0-3])$/.test(c))
  )
    issues.push("trace");
  if (
    scopeKeys.some(
      (k) =>
        !text(row[k]) &&
        !(row.result !== "human" && ["turn", "target", "action"].includes(k) && row[k] === null)
    ) ||
    !["macos", "windows"].includes(row.platform) ||
    !["live", "cross-build", "isolated", "browser"].includes(row.fixture)
  )
    issues.push("scope");
  if (row.artifact !== null && !safePath(row.artifact)) issues.push("artifact");
  if (row.result === "untested") {
    if (
      row.command !== null ||
      row.artifact !== null ||
      row.verifier !== null ||
      row.specReview !== null ||
      row.qualityReview !== null ||
      row.observation != null ||
      row.failure != null ||
      (text(row.reason) && row.reason.trim().toLowerCase() === "observed")
    )
      issues.push("unexecuted");
    return issues;
  }
  if (row.result === "blocked") {
    // 可登记前置检查及其凭证。实际失败须按 failed 记录首因和返回步骤。
    if (row.observation != null || row.failure != null) issues.push("blocked");
    return issues;
  }
  if (!text(row.command) || !text(row.artifact)) issues.push("execution");
  if (row.result === "failed") {
    const f = row.failure;
    if (
      !f ||
      !text(f.first) ||
      !text(f.last) ||
      !text(f.next) ||
      !Array.isArray(f.unverified) ||
      !f.unverified.every(text) ||
      typeof f.possiblySubmitted !== "boolean"
    )
      issues.push("failure");
    return issues;
  }
  if (row.failure || !text(row.verifier) || row.verifier.trim() === row.worker?.trim())
    issues.push("verification");
  for (const key of ["specReview", "qualityReview"] as const) {
    const r = row[key];
    if (r?.verdict !== "pass" || !text(r.reviewer) || r.reviewer.trim() === row.worker?.trim())
      issues.push(key);
  }
  if (row.result === "human") issues.push(...checkLive(row));
  else if (row.result !== "automation" || row.fixture === "live" || row.observation)
    issues.push("result");
  return issues;
}
