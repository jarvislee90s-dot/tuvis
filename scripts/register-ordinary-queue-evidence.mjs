#!/usr/bin/env node
// =============================================================================
// register-ordinary-queue-evidence.mjs —— 普通队列语义证据的**本地离线登记**
// =============================================================================
//
// 计划：`docs/engineering/plans/2026-12-12-codex-ordinary-dev-native-send-repair.md`
// Task 3「登记与对外契约」。
//
// ## 为什么是本地脚本 + 证据文件（而不是 HTTP 接口）
//
// * **不能**从远程请求 / WebView / 环境路径写入准入记录——那等于把写权限
//   交给外部输入；
// * 不需要新增 HTTP 接口或迁移真实账本；
// * 取证端与运行端共用同一套规则与黄金向量（Rust 侧 `capability.rs` 同值）。
//
// 代价：需要维护受控文件权限、原子替换、撤销与格式演进。
//
// ## 纪律
//
// * 写入位置**固定**为 `<LOCALAPPDATA>\Tuvis\CodexOrdinaryNativeDev\evidence-v1.json`，
//   脚本**不接受**任意目标路径（`--out` 等一律拒绝）；
// * 只由本地操作者执行；仓库内报告**不是**应用自动信任源；
// * 校验不完整 / 冲突 / 失败记录一律拒绝，**绝不**从版本号、Markdown 结论或
//   手写布尔开关生成批准；
// * 信任边界是本机用户：文件摘要用于完整性检查，不能抵御同权限恶意篡改。
//
// ## CLI
//
// ```bash
// node scripts/register-ordinary-queue-evidence.mjs --report <file> --verify-only
// node scripts/register-ordinary-queue-evidence.mjs --report <file> --register
// node scripts/register-ordinary-queue-evidence.mjs --revoke --fingerprint <hex>
// ```
// =============================================================================

import { createHash } from "node:crypto";
import {
  chmodSync,
  closeSync,
  existsSync,
  lstatSync,
  mkdirSync,
  openSync,
  readFileSync,
  renameSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { spawnSync } from "node:child_process";
import path from "node:path";

/** 语义复用键 F 的领域串（与 Rust `capability.rs` 逐字一致）。 */
const FINGERPRINT_DOMAIN = "tuvis-ordinary-queue-contract/v1:";
/** 规则代际 / 契约格式号（与 Rust `CONTRACT_RULE_VERSION` 一致）。 */
const CONTRACT_RULE_VERSION = 1;
/** 证据文件 schema 版本（与 Rust `EVIDENCE_SCHEMA_VERSION` 一致）。 */
const EVIDENCE_SCHEMA_VERSION = 1;
/** 本批唯一允许登记的操作。 */
const WRITE_OPERATION = "enqueue_loaded_idle_text";
/** 报告必须申报的**操作形态**（与计划 Task 3「语义复用键」的 scope 同口径）。 */
export const WINDOWS_REQUIRED_SCOPE =
  "windows/codex-desktop-app/same-package-cli-queue/loaded-idle-original-thread/text";
export const MACOS_REQUIRED_SCOPE =
  "macos/codex-desktop-app/same-package-cli-queue/loaded-idle-original-thread/text";
export function requiredScopeForPlatform(platform = process.platform) {
  return platform === "darwin" ? MACOS_REQUIRED_SCOPE : WINDOWS_REQUIRED_SCOPE;
}
/** 证据文件相对平台应用数据根目录的固定段（Windows: `%LOCALAPPDATA%`；macOS: `~/Library/Application Support`）。 */
const EVIDENCE_RELATIVE_SEGMENTS = ["Tuvis", "CodexOrdinaryNativeDev", "evidence-v1.json"];

// =============================================================================
// 规范 JSON
// =============================================================================

/**
 * 规范 JSON：对象键**字典序**、无多余空白、只允许整数/字符串/布尔/数组/对象。
 *
 * 拒绝浮点与非整数数字（证据契约只用整数）。
 */
export function canonicalJson(value) {
  return encode(value);
}

function encode(value) {
  if (value === null || value === undefined) {
    throw new Error("canonical_json_null_not_allowed");
  }
  if (typeof value === "boolean") return value ? "true" : "false";
  if (typeof value === "number") {
    if (!Number.isInteger(value)) throw new Error("canonical_json_float_not_allowed");
    return String(value);
  }
  if (typeof value === "string") return JSON.stringify(value);
  if (Array.isArray(value)) return `[${value.map(encode).join(",")}]`;
  if (typeof value === "object") {
    const keys = Object.keys(value).sort();
    return `{${keys.map((key) => `${JSON.stringify(key)}:${encode(value[key])}`).join(",")}}`;
  }
  throw new Error(`canonical_json_unsupported_type:${typeof value}`);
}

/**
 * 解析报告 JSON 文本：**先**在原文层拒绝重复键，再按规范 JSON 规则校验。
 */
export function parseReportJson(raw) {
  if (typeof raw !== "string") throw new Error("report_must_be_json_text");
  rejectDuplicateKeys(raw);
  let parsed;
  try {
    parsed = JSON.parse(raw);
  } catch (error) {
    throw new Error(`report_invalid_json:${error.message}`, { cause: error });
  }
  // 规范 JSON 规则同样适用于整个报告（拒绝浮点/ null 值）。
  encode(parsed);
  return parsed;
}

/** 原文层拒绝重复键（任意嵌套对象层级）。 */
function rejectDuplicateKeys(raw) {
  const stack = [];
  let pendingString = null;
  for (let index = 0; index < raw.length; index += 1) {
    const ch = raw[index];
    if (ch === "{") {
      stack.push({ keys: new Set(), isObject: true });
    } else if (ch === "[") {
      stack.push({ keys: new Set(), isObject: false });
    } else if (ch === "}" || ch === "]") {
      stack.pop();
      pendingString = null;
    } else if (ch === '"') {
      let text = "";
      index += 1;
      while (index < raw.length) {
        const next = raw[index];
        if (next === "\\") {
          text += raw[index + 1] ?? "";
          index += 2;
          continue;
        }
        if (next === '"') break;
        text += next;
        index += 1;
      }
      pendingString = text;
    } else if (ch === ":") {
      const frame = stack[stack.length - 1];
      if (frame?.isObject && pendingString !== null) {
        if (frame.keys.has(pendingString)) {
          throw new Error(`report_duplicate_key:${pendingString}`);
        }
        frame.keys.add(pendingString);
        pendingString = null;
      }
    } else if (ch === ",") {
      pendingString = null;
    }
  }
}

// =============================================================================
// 指纹
// =============================================================================

function sha256Hex(text) {
  return createHash("sha256").update(text, "utf8").digest("hex");
}

/** 分项摘要：`SHA-256(规范 JSON 本体)`（**无**领域串）。 */
export function contractHash(value) {
  return sha256Hex(canonicalJson(value));
}

/** 整体 F：`SHA-256(领域串 || 规范 JSON{argv,formal,storage})`（**不含** ruleVersion）。 */
export function computeFingerprint(contracts) {
  const canonical = canonicalJson({
    argv: contracts.argv,
    formal: contracts.formal,
    storage: contracts.storage,
  });
  return sha256Hex(`${FINGERPRINT_DOMAIN}${canonical}`);
}

// =============================================================================
// 报告校验
// =============================================================================

/**
 * 校验一份脱敏取证报告；不合规直接抛错。
 *
 * 合规返回 `{ operation, fingerprint, argvHash, storageHash, formalHash, ruleVersion }`。
 */
export function validateReport(report, options = {}) {
  if (report === null || typeof report !== "object" || Array.isArray(report)) {
    throw new Error("report_not_object");
  }
  if (report.schemaVersion !== EVIDENCE_SCHEMA_VERSION) {
    throw new Error("report_schema_version_unsupported");
  }
  if (report.operation !== WRITE_OPERATION) {
    throw new Error("report_operation_not_supported");
  }
  if (report.ruleVersion !== CONTRACT_RULE_VERSION) {
    throw new Error("report_rule_version_mismatch");
  }
  const contracts = report.contracts;
  if (contracts === null || typeof contracts !== "object") {
    throw new Error("report_contracts_missing");
  }
  for (const section of ["argv", "storage", "formal"]) {
    const value = contracts[section];
    if (value === null || typeof value !== "object" || Array.isArray(value)) {
      throw new Error(`report_contract_missing:${section}`);
    }
    // 空对象不是契约：三项契约各自必须有**实质字段**，否则「只写 {} 也算齐备」
    // 会让不完整报告通过校验。
    if (Object.keys(value).length === 0) {
      throw new Error(`report_contract_empty:${section}`);
    }
  }
  // 每步退出码必须齐备且全为 0（未提供 = 未取证，不得当作成功）。
  if (!Array.isArray(report.exitCodes) || report.exitCodes.length === 0) {
    throw new Error("report_exit_codes_missing");
  }
  if (report.exitCodes.some((code) => code !== 0)) {
    throw new Error("report_exit_codes_nonzero");
  }
  // scope 必须是当前平台规定的形态（与 Rust 侧 `SemanticEvidence::scope` 同口径）。
  const expectedScope =
    options.expectedScope ?? requiredScopeForPlatform(options.platform ?? process.platform);
  if (report.scope !== expectedScope) {
    throw new Error("report_scope_mismatch");
  }
  // observedAt 必须是 ISO-8601 UTC（`YYYY-MM-DDTHH:MM:SSZ`）。
  if (
    typeof report.observedAt !== "string" ||
    !/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z$/.test(report.observedAt)
  ) {
    throw new Error("report_observed_at_invalid");
  }
  // 取证事实必须逐项成立（任一不成立即拒绝）。
  const facts = [
    ["attemptCount", 1],
    ["receiptMatched", true],
    ["sameGeneration", true],
    ["exactUserCount", 1],
    ["sameTurnReply", true],
    ["taskComplete", true],
    ["inflightAfter", 0],
    ["verdict", "verified"],
  ];
  for (const [key, expected] of facts) {
    if (report[key] !== expected) {
      throw new Error(`report_fact_not_satisfied:${key}`);
    }
  }
  const fingerprint = computeFingerprint(contracts);
  const argvHash = contractHash(contracts.argv);
  const storageHash = contractHash(contracts.storage);
  const formalHash = contractHash(contracts.formal);
  // 报告自带的摘要若与重算不一致 ⇒ 冲突（绝不接受"报告说了算"）。
  if (report.fingerprint !== undefined && report.fingerprint !== fingerprint) {
    throw new Error("report_fingerprint_conflict");
  }
  if (report.argvHash !== undefined && report.argvHash !== argvHash) {
    throw new Error("report_argv_hash_conflict");
  }
  if (report.storageHash !== undefined && report.storageHash !== storageHash) {
    throw new Error("report_storage_hash_conflict");
  }
  if (report.formalHash !== undefined && report.formalHash !== formalHash) {
    throw new Error("report_formal_hash_conflict");
  }
  return {
    operation: report.operation,
    fingerprint,
    argvHash,
    storageHash,
    formalHash,
    ruleVersion: report.ruleVersion,
  };
}

// =============================================================================
// 证据文件读写（固定路径 + 原子替换）
// =============================================================================

/** 证据文件的**固定**路径（`<root>/Tuvis/CodexOrdinaryNativeDev/evidence-v1.json`）。 */
export function evidencePathForRoot(localAppDataRoot) {
  if (typeof localAppDataRoot !== "string" || localAppDataRoot.length === 0) {
    throw new Error("local_app_data_root_missing");
  }
  return path.join(localAppDataRoot, ...EVIDENCE_RELATIVE_SEGMENTS);
}

function readStore(localAppDataRoot) {
  const file = evidencePathForRoot(localAppDataRoot);
  if (!existsSync(file)) {
    return { schemaVersion: EVIDENCE_SCHEMA_VERSION, records: [] };
  }
  const parsed = parseReportJson(readFileSync(file, "utf8"));
  const records = Array.isArray(parsed.records) ? parsed.records : [];
  return { schemaVersion: EVIDENCE_SCHEMA_VERSION, records };
}

/** 证据目录/文件禁止重解析点（符号链接 / junction），否则会写到别处。 */
function assertNoReparsePoint(target) {
  const stat = lstatSync(target);
  if (stat.isSymbolicLink()) {
    throw new Error(`证据路径为重解析点时必须拒绝写入: ${target}`);
  }
}

/** 逐段检查路径链无符号链接（macOS / POSIX 纵深防御；悬空符号链接同样拒绝）。 */
function assertNoSymlinkSegments(target, root) {
  const resolvedRoot = path.resolve(root);
  let current = path.resolve(target);
  while (true) {
    try {
      assertNoReparsePoint(current);
    } catch (error) {
      if (error?.code !== "ENOENT") {
        throw error;
      }
    }
    if (current === resolvedRoot) break;
    const parent = path.dirname(current);
    if (parent === current) break;
    current = parent;
  }
}

/** 确保证据目录存在且权限受限（macOS: `0o700`）。 */
function ensureSecureEvidenceDir(dir, root) {
  if (process.platform === "darwin") {
    assertNoSymlinkSegments(dir, root);
    mkdirSync(dir, { recursive: true, mode: 0o700 });
    assertNoSymlinkSegments(dir, root);
    chmodSync(dir, 0o700);
    return;
  }
  mkdirSync(dir, { recursive: true });
  assertNoReparsePoint(dir);
}

/** 给证据文件设置「仅当前用户」的权限/ACL（Windows: `icacls`；macOS: `chmod 0600`）。 */
function applyCurrentUserAcl(file) {
  if (process.platform === "darwin") {
    chmodSync(file, 0o600);
    return;
  }
  if (process.platform !== "win32") {
    return;
  }
  const user = process.env.USERNAME;
  if (!user) {
    return;
  }
  // `/inheritance:r /grant:r <user>:F`：移除继承、只授予当前用户完全控制。
  const result = spawnSync("icacls", [file, "/inheritance:r", "/grant:r", `${user}:F`], {
    stdio: "ignore",
  });
  if (result.status !== 0) {
    throw new Error("证据文件 ACL 设置失败（icacls 非零退出）");
  }
}

/** 同目录临时文件 + rename 原子替换（不留临时文件）。 */
/**
 * 同目录独占锁：`wx` 打开即原子创建，已存在则失败（不阻塞、不覆盖）。
 *
 * 为什么需要：两次并发 `--register` 会各自 read-modify-write 整份 store，
 * 后写者用陈旧快照覆盖先写者 ⇒ 丢记录。锁只保护「读-改-写」这一小段，
 * 不覆盖报告校验与指纹计算。
 */
const STORE_LOCK_RETRY_MS = 25;
const STORE_LOCK_TIMEOUT_MS = 10_000;

function acquireStoreLock(dir) {
  const lockPath = path.join(dir, "evidence-v1.json.lock");
  const deadline = Date.now() + STORE_LOCK_TIMEOUT_MS;
  for (;;) {
    try {
      const fd = openSync(lockPath, "wx");
      writeFileSync(fd, String(process.pid));
      return { fd, lockPath };
    } catch (error) {
      if (error?.code !== "EEXIST") {
        throw error;
      }
      if (Date.now() > deadline) {
        throw new Error("evidence_store_locked", { cause: error });
      }
      sleepFor(STORE_LOCK_RETRY_MS);
    }
  }
}

function releaseStoreLock(lock) {
  if (!lock) return;
  try {
    closeSync(lock.fd);
  } catch {
    /* 已关闭 */
  }
  rmSync(lock.lockPath, { force: true });
}

/** 同步睡眠（Node 无同步 sleep；这里用 Atomics.wait 在不阻塞事件循环之外的方式等待）。 */
function sleepFor(ms) {
  Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, ms);
}

/** 在**已持锁**前提下写入 store（调用方负责 acquire/release）。 */
function writeStoreLocked(localAppDataRoot, store) {
  const file = evidencePathForRoot(localAppDataRoot);
  const dir = path.dirname(file);
  ensureSecureEvidenceDir(dir, localAppDataRoot);
  if (existsSync(file)) {
    assertNoReparsePoint(file);
  }
  const temp = path.join(dir, `evidence-v1.json.tmp-${process.pid}-${Date.now()}`);
  try {
    writeFileSync(
      temp,
      `${JSON.stringify(store, null, 2)}
`,
      process.platform === "darwin" ? { encoding: "utf8", mode: 0o600 } : "utf8"
    );
    // 先给临时文件设权限/ACL，再原子替换：目标一出现就已受限。
    applyCurrentUserAcl(temp);
    renameSync(temp, file);
    applyCurrentUserAcl(file);
  } catch (error) {
    rmSync(temp, { force: true });
    throw error;
  }
}

/** 单次写入（无并发保护；仅供内部/测试的简单场景，正式登记走 `withStoreLock`）。 */
function writeStore(localAppDataRoot, store) {
  withStoreLock(localAppDataRoot, () => writeStoreLocked(localAppDataRoot, store));
}

/**
 * 在**同目录独占锁**内执行整段「读-改-写」。
 *
 * 锁必须覆盖读与写两侧：只保护写仍会让两个并发登记各自基于陈旧快照覆盖对方。
 */
function withStoreLock(localAppDataRoot, work) {
  const dir = path.dirname(evidencePathForRoot(localAppDataRoot));
  ensureSecureEvidenceDir(dir, localAppDataRoot);
  const lock = acquireStoreLock(dir);
  try {
    return work();
  } finally {
    releaseStoreLock(lock);
  }
}

/**
 * 登记一份已审核报告（写入固定路径）。
 *
 * **撤销优先**：同一 `(operation, fingerprint)` 若已存在撤销记录，本次登记被拒绝
 * ——旧报告不得覆盖撤销。
 */
export function registerReport({ report, localAppDataRoot }) {
  const summary = validateReport(report);
  // 整段「读-改-写」都在同一把独占锁内：并发登记不得互相覆盖。
  return withStoreLock(localAppDataRoot, () => {
    const store = readStore(localAppDataRoot);
    const existing = store.records.find(
      (record) =>
        record.operation === summary.operation && record.fingerprint === summary.fingerprint
    );
    if (existing?.revoked === true) {
      throw new Error("evidence_revoked_cannot_reregister");
    }
    const record = {
      operation: summary.operation,
      scope: typeof report.scope === "string" ? report.scope : "",
      ruleVersion: summary.ruleVersion,
      observedAt: typeof report.observedAt === "string" ? report.observedAt : "",
      fingerprint: summary.fingerprint,
      argvHash: summary.argvHash,
      storageHash: summary.storageHash,
      formalHash: summary.formalHash,
      revoked: false,
      attemptCount: report.attemptCount,
      receiptMatched: report.receiptMatched,
      sameGeneration: report.sameGeneration,
      exactUserCount: report.exactUserCount,
      sameTurnReply: report.sameTurnReply,
      taskComplete: report.taskComplete,
      inflightAfter: report.inflightAfter,
      verdict: report.verdict,
    };
    const others = store.records.filter(
      (item) => !(item.operation === record.operation && item.fingerprint === record.fingerprint)
    );
    writeStoreLocked(localAppDataRoot, {
      schemaVersion: EVIDENCE_SCHEMA_VERSION,
      records: [...others, record],
    });
    return record;
  });
}

/** 本地撤销（只允许本地调用；同样原子替换）。 */
export function revokeEvidence({ localAppDataRoot, operation, fingerprint }) {
  const store = readStore(localAppDataRoot);
  let found = false;
  const records = store.records.map((record) => {
    if (record.operation === operation && record.fingerprint === fingerprint) {
      found = true;
      return { ...record, revoked: true };
    }
    return record;
  });
  if (!found) throw new Error("evidence_record_not_found");
  writeStore(localAppDataRoot, { schemaVersion: EVIDENCE_SCHEMA_VERSION, records });
  return records.filter(
    (record) => record.operation === operation && record.fingerprint === fingerprint
  )[0];
}

// =============================================================================
// CLI
// =============================================================================

const KNOWN_FLAGS = new Set([
  "--report",
  "--verify-only",
  "--register",
  "--revoke",
  "--fingerprint",
]);

function parseArgs(argv) {
  const parsed = {
    report: null,
    verifyOnly: false,
    register: false,
    revoke: false,
    fingerprint: null,
  };
  for (let index = 0; index < argv.length; index += 1) {
    const arg = argv[index];
    if (!KNOWN_FLAGS.has(arg)) {
      throw new Error(`unknown_argument:${arg}`);
    }
    switch (arg) {
      case "--report":
        parsed.report = argv[index + 1] ?? null;
        index += 1;
        break;
      case "--verify-only":
        parsed.verifyOnly = true;
        break;
      case "--register":
        parsed.register = true;
        break;
      case "--revoke":
        parsed.revoke = true;
        break;
      case "--fingerprint":
        parsed.fingerprint = argv[index + 1] ?? null;
        index += 1;
        break;
      default:
        break;
    }
  }
  return parsed;
}

function main(argv) {
  let args;
  try {
    args = parseArgs(argv);
  } catch (error) {
    console.error(`[ordinary-evidence] FAILED ${error.message}`);
    return 2;
  }
  const root =
    process.platform === "darwin"
      ? process.env.HOME
        ? path.join(process.env.HOME, "Library", "Application Support")
        : ""
      : process.env.LOCALAPPDATA;
  if (!root || root.trim() === "") {
    console.error(
      process.platform === "darwin"
        ? "[ordinary-evidence] FAILED home_dir_missing"
        : "[ordinary-evidence] FAILED local_app_data_missing"
    );
    return 2;
  }
  try {
    if (args.revoke) {
      if (!args.fingerprint) throw new Error("revoke_requires_fingerprint");
      revokeEvidence({
        localAppDataRoot: root,
        operation: WRITE_OPERATION,
        fingerprint: args.fingerprint,
      });
      console.log("[ordinary-evidence] revoked");
      return 0;
    }
    if (!args.report) throw new Error("report_required");
    const report = parseReportJson(readFileSync(args.report, "utf8"));
    const summary = validateReport(report);
    if (args.register) {
      registerReport({ report, localAppDataRoot: root });
      console.log(`[ordinary-evidence] registered fingerprint=${summary.fingerprint}`);
      return 0;
    }
    // 默认与 `--verify-only` 都是只校验、不写文件。
    console.log(`[ordinary-evidence] verified fingerprint=${summary.fingerprint}`);
    return 0;
  } catch (error) {
    console.error(`[ordinary-evidence] FAILED ${error.message}`);
    return 1;
  }
}

const invokedDirectly =
  process.argv[1] !== undefined &&
  path.resolve(process.argv[1]) ===
    path.resolve(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1"));

if (invokedDirectly) {
  process.exit(main(process.argv.slice(2)));
}
