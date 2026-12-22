// 普通队列语义证据登记脚本测试（RED，计划 Task 3 Step 1/Step 5）。
//
// 计划：`docs/engineering/plans/2026-12-12-codex-ordinary-dev-native-send-repair.md`
// Task 3「登记与对外契约」：脚本尚不存在时本文件应整体因模块缺失而失败
// （`ERR_MODULE_NOT_FOUND`），这是预期 RED；主代理实现
// `scripts/register-ordinary-queue-evidence.mjs` 后须重跑确认全绿。
//
// **期望脚本契约**（由主代理实现时以此为准）：
// * 导出：`canonicalJson`、`contractHash`、`computeFingerprint`、
//   `parseReportJson`、`validateReport`、`evidencePathForRoot`、
//   `registerReport`、`revokeEvidence`（具名导出，ESM）。
// * 规范 JSON：键排序、紧凑无空白、只许整数（拒绝浮点）；
//   `parseReportJson` 额外拒绝重复键（任意嵌套层级，原文层检测）。
// * 指纹：`computeFingerprint(contracts)` =
//   SHA-256 十六进制（领域串 `tuvis-ordinary-queue-contract/v1:` +
//   `canonicalJson({argv, formal, storage})`）；
//   `contractHash(value)` = SHA-256 十六进制（`canonicalJson(value)` 本体）。
// * `validateReport(report)`：不合规必须抛错；合规返回
//   `{ operation, fingerprint, argvHash, storageHash, formalHash, ruleVersion }`。
//   校验：`schemaVersion===1`、`operation==="enqueue_loaded_idle_text"`、
//   三项契约齐备、`attemptCount===1`、`receiptMatched===true`、
//   `sameGeneration===true`、`exactUserCount===1`、`sameTurnReply===true`、
//   `taskComplete===true`、`inflightAfter===0`、`verdict==="verified"`；
//   报告自带 `fingerprint` / 分项摘要时必须与重算一致（冲突即拒）。
// * `evidencePathForRoot(localAppDataRoot)` 固定返回
//   `<root>/Tuvis/CodexOrdinaryNativeDev/evidence-v1.json`；
//   `registerReport({ report, localAppDataRoot })` 只写该路径
//   （同目录临时文件 + rename 原子替换），无任意目标路径参数；
//   已撤销记录不得被同一报告重新登记覆盖。
// * `revokeEvidence({ localAppDataRoot, operation, fingerprint })`
//   把对应记录标记 `revoked:true`（同样原子替换）。
// * CLI：`node scripts/register-ordinary-queue-evidence.mjs --report <file>`
//   `--verify-only`（校验且不写文件）/ `--register`（校验并登记）；
//   `--revoke --fingerprint <hex>`（本地撤销）。根目录取环境变量
//   `LOCALAPPDATA`（缺失则非零退出）；未知参数非零退出且不写任何文件。
//
// 纪律：全部用 `mkdtempSync` 临时根，绝不写真实 `%LOCALAPPDATA%`；
// 黄金向量与 Rust 侧 `ordinary_dev_native_send_capability_` 组同值。
//
// 用法：`node --test scripts/register-ordinary-queue-evidence.test.mjs`

import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  statSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterEach, beforeEach, describe, it } from "node:test";
import { fileURLToPath } from "node:url";

import {
  canonicalJson,
  computeFingerprint,
  contractHash,
  evidencePathForRoot,
  MACOS_REQUIRED_SCOPE,
  parseReportJson,
  registerReport,
  requiredScopeForPlatform,
  revokeEvidence,
  validateReport,
  WINDOWS_REQUIRED_SCOPE,
} from "./register-ordinary-queue-evidence.mjs";

const SCRIPT_PATH = fileURLToPath(
  new URL("./register-ordinary-queue-evidence.mjs", import.meta.url)
);

// 与 Rust 生产契约（`probe::canonical_argv_contract` / `canonical_storage_contract` /
// `canonical_formal_contract`）**逐字同源**：跨端必须得到同一个 F，否则真实取证
// 报告会被登记脚本拒绝。任何一侧改契约形状都必须同时更新这组值与 Rust 断言。
const GOLDEN_F = "71c1060a174b1d1c070ad4f2a770c7ff46d0814994897e1ba8e7f19e7c317e1a";
const GOLDEN_ARGV_HASH = "09555f71b677683c32dc64083bf449d979df47c216cc26f11eb68cb1f82d2951";
const GOLDEN_FORMAL_HASH = "7447feb393dc6f45d763d363a9d320d953019f76a056320c74b7e24dfa9b92ee";
const GOLDEN_STORAGE_HASH = "2ec74bf4a8c065b0cae0139ec308600df75f9e54a0a82320b0e2ffab7355e8e3";

/** 固定契约（与仓内黄金向量定义同源；键序在对象字面量中故意不排序）。 */
const GOLDEN_CONTRACTS = {
  argv: {
    subcommand: "queue",
    // 生产 `parse_queue_usage` 按参数名排序 ⇒ `--message` 在前。
    requiredParams: [
      { name: "--message", valueName: "TEXT", required: true, semantic: "message text" },
      { name: "--thread", valueName: "THREAD", required: true, semantic: "thread id" },
    ],
    forbiddenParams: ["--resume", "--remote", "--profile", "--strict-config"],
  },
  storage: {
    migrations: [
      { version: 1, description: "create queued items" },
      { version: 2, description: "create queued thread revisions" },
    ],
    tables: [
      {
        name: "queued_items",
        columns: [
          { name: "id", type: "TEXT", notNull: true, primaryKey: true, primaryKeyOrder: 1 },
          { name: "thread_id", type: "TEXT", notNull: true, primaryKey: false },
          { name: "payload_json", type: "TEXT", notNull: true, primaryKey: false },
          { name: "queue_order", type: "INTEGER", notNull: true, primaryKey: false },
          { name: "created_at_ms", type: "INTEGER", notNull: true, primaryKey: false },
          { name: "updated_at_ms", type: "INTEGER", notNull: true, primaryKey: false },
        ],
      },
      {
        name: "queued_thread_revisions",
        columns: [
          {
            name: "revision",
            type: "INTEGER",
            notNull: true,
            primaryKey: true,
            primaryKeyOrder: 1,
          },
          { name: "thread_id", type: "TEXT", notNull: true, primaryKey: false },
        ],
      },
    ],
  },
  formal: {
    stateColumns: ["archived", "id", "rollout_path", "source"],
    historyColumns: [
      "created_at_ms",
      "item_json",
      "item_type",
      "rollout_ordinal",
      "status",
      "thread_id",
      "turn_id",
    ],
    rolloutEventShapes: ["session_meta", "event_msg", "response_item"],
    sourceAllowlist: ["app"],
    originators: ["codex-desktop-app"],
    userRecordRule:
      "response_item message role=user (非中止墓碑) 或 event_msg userMessage item_completed",
    completionRule:
      "event_msg task_started → 同回合 response_item message role=assistant（排除 commentary、正文非空）→ event_msg task_complete",
    parserRuleVersion: 1,
  },
};

/** 合规报告（脱敏取证 JSON 形状；不得含真实标识/正文/路径）。 */
function validReport() {
  return {
    schemaVersion: 1,
    operation: "enqueue_loaded_idle_text",
    scope: requiredScopeForPlatform(),
    ruleVersion: 1,
    observedAt: "2026-12-12T00:00:00Z",
    contracts: structuredClone(GOLDEN_CONTRACTS),
    fingerprint: GOLDEN_F,
    argvHash: GOLDEN_ARGV_HASH,
    storageHash: GOLDEN_STORAGE_HASH,
    formalHash: GOLDEN_FORMAL_HASH,
    attemptCount: 1,
    receiptMatched: true,
    sameGeneration: true,
    exactUserCount: 1,
    sameTurnReply: true,
    taskComplete: true,
    inflightAfter: 0,
    verdict: "verified",
    // 各步退出码（B5：必须齐备且全为 0，未提供不得当作成功）。
    exitCodes: [0, 0, 0, 0, 0],
  };
}

let sandbox;
const ORIGINAL_LOCALAPPDATA = process.env.LOCALAPPDATA;

beforeEach(() => {
  sandbox = mkdtempSync(path.join(tmpdir(), "tuvis-ordinary-evidence-"));
});

afterEach(() => {
  rmSync(sandbox, { recursive: true, force: true });
  if (ORIGINAL_LOCALAPPDATA === undefined) delete process.env.LOCALAPPDATA;
  else process.env.LOCALAPPDATA = ORIGINAL_LOCALAPPDATA;
});

function readEvidenceStore(root) {
  return JSON.parse(readFileSync(evidencePathForRoot(root), "utf8"));
}

function runCli(args, localAppDataRoot) {
  return spawnSync(process.execPath, [SCRIPT_PATH, ...args], {
    encoding: "utf8",
    env: {
      ...process.env,
      LOCALAPPDATA: localAppDataRoot,
      HOME: localAppDataRoot,
    },
  });
}

function cliRootForPlatform(baseRoot) {
  return process.platform === "darwin"
    ? path.join(baseRoot, "Library", "Application Support")
    : baseRoot;
}

describe("规范化黄金向量", () => {
  it("固定契约算出写死的期望 F 与三项分项摘要", () => {
    assert.equal(computeFingerprint(structuredClone(GOLDEN_CONTRACTS)), GOLDEN_F);
    assert.equal(contractHash(GOLDEN_CONTRACTS.argv), GOLDEN_ARGV_HASH);
    assert.equal(contractHash(GOLDEN_CONTRACTS.storage), GOLDEN_STORAGE_HASH);
    assert.equal(contractHash(GOLDEN_CONTRACTS.formal), GOLDEN_FORMAL_HASH);
  });

  it("规范 JSON 与键序无关且紧凑有序", () => {
    const left = canonicalJson({ b: 1, a: { d: 4, c: 3 } });
    const right = canonicalJson({ a: { c: 3, d: 4 }, b: 1 });
    assert.equal(left, right);
    assert.equal(left, '{"a":{"c":3,"d":4},"b":1}');
  });

  it("拒绝浮点与非整数数字", () => {
    assert.throws(() => canonicalJson({ version: 1.5 }));
    assert.throws(() => parseReportJson('{"version":1.5}'));
  });

  it("拒绝重复键（含嵌套）", () => {
    assert.throws(() => parseReportJson('{"a":1,"a":2}'));
    assert.throws(() => parseReportJson('{"a":{"x":1,"x":2}}'));
  });
});

describe("报告校验", () => {
  it("合规报告校验通过并返回重算指纹", () => {
    const summary = validateReport(validReport());
    assert.equal(summary.fingerprint, GOLDEN_F);
    assert.equal(summary.operation, "enqueue_loaded_idle_text");
  });

  it("拒绝不完整记录", () => {
    const missingStorage = validReport();
    delete missingStorage.contracts.storage;
    assert.throws(() => validateReport(missingStorage));

    const missingAttempt = validReport();
    delete missingAttempt.attemptCount;
    assert.throws(() => validateReport(missingAttempt));

    const missingContracts = validReport();
    delete missingContracts.contracts;
    assert.throws(() => validateReport(missingContracts));
  });

  it("拒绝冲突记录（指纹/分项摘要与重算不一致）", () => {
    const badFingerprint = validReport();
    badFingerprint.fingerprint = "0".repeat(64);
    assert.throws(() => validateReport(badFingerprint));

    const badStorageHash = validReport();
    badStorageHash.storageHash = "0".repeat(64);
    assert.throws(() => validateReport(badStorageHash));
  });

  it("拒绝失败记录（verdict 非 verified 等任一取证事实不成立）", () => {
    for (const mutate of [
      (r) => {
        r.verdict = "failed";
      },
      (r) => {
        r.receiptMatched = false;
      },
      (r) => {
        r.sameGeneration = false;
      },
      (r) => {
        r.attemptCount = 2;
      },
      (r) => {
        r.attemptCount = 0;
      },
      (r) => {
        r.exactUserCount = 0;
      },
      (r) => {
        r.sameTurnReply = false;
      },
      (r) => {
        r.taskComplete = false;
      },
      (r) => {
        r.inflightAfter = 1;
      },
    ]) {
      const report = validReport();
      mutate(report);
      assert.throws(() => validateReport(report));
    }
  });

  it("拒绝从版本号、Markdown 结论与手写布尔开关生成批准", () => {
    // 只有版本号 + 结论文本 + 布尔开关，没有三项契约与取证事实。
    assert.throws(() =>
      validateReport({ verdict: "verified", approved: true, packageVersion: "26.1209.2770.0" })
    );
    assert.throws(() => validateReport("# 取证结论：通过"));
    assert.throws(() => parseReportJson("# 取证结论：通过"));
    assert.throws(() => validateReport(null));
    assert.throws(() => validateReport("verified"));
  });
});

describe("固定路径与原子登记", () => {
  it("证据路径固定在 LOCALAPPDATA 根下的 Tuvis/CodexOrdinaryNativeDev 目录", () => {
    const expected = path.join(sandbox, "Tuvis", "CodexOrdinaryNativeDev", "evidence-v1.json");
    assert.equal(evidencePathForRoot(sandbox), expected);
  });

  it("登记写入固定路径且无临时文件残留（原子替换）", () => {
    registerReport({ report: validReport(), localAppDataRoot: sandbox });

    const store = readEvidenceStore(sandbox);
    assert.equal(store.records.length, 1);
    assert.equal(store.records[0].fingerprint, GOLDEN_F);
    assert.equal(store.records[0].operation, "enqueue_loaded_idle_text");
    assert.equal(store.records[0].revoked, false);

    const dir = path.dirname(evidencePathForRoot(sandbox));
    assert.deepEqual(readdirSync(dir), ["evidence-v1.json"]);
  });

  it("撤销后旧报告不得覆盖撤销状态", () => {
    registerReport({ report: validReport(), localAppDataRoot: sandbox });
    revokeEvidence({
      localAppDataRoot: sandbox,
      operation: "enqueue_loaded_idle_text",
      fingerprint: GOLDEN_F,
    });
    assert.equal(readEvidenceStore(sandbox).records[0].revoked, true);

    // 再次以同一旧报告登记：或抛错，或幂等跳过；终态必须仍为已撤销。
    try {
      registerReport({ report: validReport(), localAppDataRoot: sandbox });
    } catch {
      // 拒绝重复登记同样满足「旧报告不得覆盖撤销」。
    }
    const store = readEvidenceStore(sandbox);
    assert.equal(store.records[0].revoked, true, "撤销状态不得被旧报告覆盖");
    assert.deepEqual(readdirSync(path.dirname(evidencePathForRoot(sandbox))), ["evidence-v1.json"]);
  });
});

describe("CLI 边界", () => {
  it("--verify-only 只校验不写证据文件", () => {
    const reportPath = path.join(sandbox, "report.json");
    writeFileSync(reportPath, JSON.stringify(validReport()), "utf8");

    const result = runCli(["--report", reportPath, "--verify-only"], sandbox);
    assert.equal(result.status, 0, `verify-only 应成功: ${result.stderr}`);
    assert.equal(existsSync(evidencePathForRoot(sandbox)), false);
  });

  it("--register 在 LOCALAPPDATA 临时根下写固定路径", () => {
    const reportPath = path.join(sandbox, "report.json");
    writeFileSync(reportPath, JSON.stringify(validReport()), "utf8");

    const result = runCli(["--report", reportPath, "--register"], sandbox);
    assert.equal(result.status, 0, `register 应成功: ${result.stderr}`);
    const root = cliRootForPlatform(sandbox);
    assert.equal(existsSync(evidencePathForRoot(root)), true);
    assert.equal(readEvidenceStore(root).records[0].fingerprint, GOLDEN_F);
  });

  it("拒绝任意目标路径参数（不接受 --out 等写路径开关）", () => {
    const reportPath = path.join(sandbox, "report.json");
    writeFileSync(reportPath, JSON.stringify(validReport()), "utf8");
    const evilPath = path.join(sandbox, "evil.json");

    const result = runCli(["--report", reportPath, "--register", "--out", evilPath], sandbox);
    assert.notEqual(result.status, 0, "任意目标路径参数必须被拒绝");
    assert.equal(existsSync(evilPath), false, "不得写入任意目标路径");
  });

  it("重复键报告文件经 CLI 必须被拒绝且不写文件", () => {
    const reportPath = path.join(sandbox, "duplicate.json");
    writeFileSync(reportPath, '{"verdict":"verified","verdict":"verified"}', "utf8");

    const result = runCli(["--report", reportPath, "--verify-only"], sandbox);
    assert.notEqual(result.status, 0, "重复键报告必须被拒绝");
    assert.equal(existsSync(evidencePathForRoot(sandbox)), false);
  });
});

// ============================================================
// B5 · validateReport 严格口径（审查未闭合项）
// ============================================================
//
// 审查原话：未验证 exitCode……未检查准确的 scope 和取证时间格式；
// contracts.argv/storage/formal 只检查 typeof === "object"，空对象和
// 数组也能通过。期望口径：三项契约必须是非空对象（数组拒绝）、报告
// 必须携带 `exitCodes` 且全为 0、`scope` 必须是规定形态、
// `observedAt` 必须是 ISO-8601 UTC 时间。下列用例均以合规
// `validReport()` 为基线、只变异一项，`validateReport` 必须抛错。

describe("B5 报告校验严格口径", () => {
  it("空对象 argv 契约被拒绝（contracts.argv = {}）", () => {
    const report = validReport();
    report.contracts.argv = {};
    assert.throws(() => validateReport(report));
  });

  it("数组当契约被拒绝（contracts.storage = []）", () => {
    const report = validReport();
    report.contracts.storage = [];
    assert.throws(() => validateReport(report));
  });

  it("缺 exitCodes 被拒绝（delete report.exitCodes）", () => {
    const report = validReport();
    delete report.exitCodes;
    assert.throws(() => validateReport(report));
  });

  it("exitCodes 含非零被拒绝（[0, 1, 0]）", () => {
    const report = validReport();
    report.exitCodes = [0, 1, 0];
    assert.throws(() => validateReport(report));
  });

  it("缺 scope 被拒绝（delete report.scope）", () => {
    const report = validReport();
    delete report.scope;
    assert.throws(() => validateReport(report));
  });

  it('scope 形状错误被拒绝（"随便"）', () => {
    const report = validReport();
    report.scope = "随便";
    assert.throws(() => validateReport(report));
  });

  it('observedAt 非 ISO 被拒绝（"2026/12/12"）', () => {
    const report = validReport();
    report.observedAt = "2026/12/12";
    assert.throws(() => validateReport(report));
  });

  it("缺 observedAt 被拒绝（delete report.observedAt）", () => {
    const report = validReport();
    delete report.observedAt;
    assert.throws(() => validateReport(report));
  });
});

// ============================================================
// T2 组：writeStore 并发互斥、重解析点拒绝与 ACL 约束（2026-12-13 审查缺陷）
// ============================================================

describe("T2 写入互斥与路径守卫", () => {
  it("两次并发登记不互相踩踏且最终文件为完整合法 JSON", async () => {
    const reportPath = path.join(sandbox, "report.json");
    writeFileSync(reportPath, JSON.stringify(validReport()), "utf8");

    const runRegister = () =>
      new Promise((resolve, reject) => {
        const child = spawn(process.execPath, [SCRIPT_PATH, "--report", reportPath, "--register"], {
          env: { ...process.env, LOCALAPPDATA: sandbox, HOME: sandbox },
        });
        child.on("error", reject);
        child.on("close", (code) => resolve(code));
      });

    const codes = await Promise.all([runRegister(), runRegister()]);
    assert.deepEqual(codes, [0, 0], `两次并发登记都应成功，实际退出码: ${codes.join(",")}`);

    // 最终文件必须是完整合法 JSON（不是半截被踩烂的写入）。
    const root = cliRootForPlatform(sandbox);
    const store = readEvidenceStore(root);
    assert.equal(store.records.length, 1, "同报告并发登记终态应恰一条记录");
    assert.equal(store.records[0].fingerprint, GOLDEN_F);
    assert.deepEqual(readdirSync(path.dirname(evidencePathForRoot(root))), ["evidence-v1.json"]);
  });

  it("writeStore 拒绝重解析点目标（父目录为链接时不得穿透写入）", () => {
    const outside = path.join(sandbox, "outside");
    mkdirSync(outside, { recursive: true });
    const linkRoot = path.join(sandbox, "link-root");
    mkdirSync(path.join(linkRoot, "Tuvis"), { recursive: true });
    const linkDir = path.join(linkRoot, "Tuvis", "CodexOrdinaryNativeDev");

    let linked = true;
    try {
      symlinkSync(outside, linkDir, "junction");
    } catch {
      linked = false;
    }

    if (!linked) {
      // 环境无法构造联接时改为源码守卫：脚本必须包含重解析点检查调用。
      const source = readFileSync(SCRIPT_PATH, "utf8");
      assert.match(
        source,
        /isSymbolicLink|symlink|lstat|REPARSE|reparse/i,
        "脚本必须包含重解析点（符号链接/联接）检查调用"
      );
      return;
    }

    assert.throws(
      () => registerReport({ report: validReport(), localAppDataRoot: linkRoot }),
      "证据目录为重解析点时必须拒绝写入"
    );
    assert.equal(
      existsSync(path.join(outside, "evidence-v1.json")),
      false,
      "不得经链接穿透写入链接目标目录"
    );
  });

  it("writeStore 须对证据文件设置当前用户 ACL 约束（源码守卫）", () => {
    // ACL 难以在 Node 测试中行为级断言（依赖真实账户权限面），按任务约定改源码守卫：
    // 脚本必须包含对当前用户 ACL 的设置调用（icacls 等价面）。
    const source = readFileSync(SCRIPT_PATH, "utf8");
    assert.match(
      source,
      /icacls|Set-Acl|currentUser.*acl|acl.*currentUser/i,
      "脚本必须包含证据文件 ACL 设置调用（icacls/Set-Acl 等价面）"
    );
  });

  it("跨平台 scope 严格隔离（darwin 拒 windows scope，win32 拒 macos scope）", () => {
    assert.equal(requiredScopeForPlatform("darwin"), MACOS_REQUIRED_SCOPE);
    assert.equal(requiredScopeForPlatform("win32"), WINDOWS_REQUIRED_SCOPE);
    assert.throws(
      () =>
        validateReport({ ...validReport(), scope: WINDOWS_REQUIRED_SCOPE }, { platform: "darwin" }),
      /report_scope_mismatch/
    );
    assert.throws(
      () =>
        validateReport({ ...validReport(), scope: MACOS_REQUIRED_SCOPE }, { platform: "win32" }),
      /report_scope_mismatch/
    );
  });

  it("macOS 登记后父目录权限为 0o700、证据文件权限为 0o600，且拒绝中间段符号链接", () => {
    if (process.platform !== "darwin") return;
    const record = registerReport({ report: validReport(), localAppDataRoot: sandbox });
    assert.equal(record.fingerprint, GOLDEN_F);
    const file = evidencePathForRoot(sandbox);
    const dir = path.dirname(file);
    assert.equal(statSync(dir).mode & 0o777, 0o700);
    assert.equal(statSync(file).mode & 0o777, 0o600);

    // 中间段符号链接（Tuvis 指向外部目录）必须被拒绝
    const outside = path.join(sandbox, "outside-seg");
    mkdirSync(outside, { recursive: true });
    const symlinkRoot = path.join(sandbox, "symlink-root");
    mkdirSync(symlinkRoot, { recursive: true });
    symlinkSync(outside, path.join(symlinkRoot, "Tuvis"));
    assert.throws(
      () => registerReport({ report: validReport(), localAppDataRoot: symlinkRoot }),
      /重解析点/
    );
    assert.equal(
      existsSync(path.join(outside, "CodexOrdinaryNativeDev", "evidence-v1.json")),
      false
    );

    // 悬空符号链接（目标不存在）同样必须被拒绝
    const danglingRoot = path.join(sandbox, "dangling-root");
    mkdirSync(danglingRoot, { recursive: true });
    symlinkSync(path.join(sandbox, "does-not-exist"), path.join(danglingRoot, "Tuvis"));
    assert.throws(
      () => registerReport({ report: validReport(), localAppDataRoot: danglingRoot }),
      /重解析点/
    );
  });

  it("cliRootForPlatform 在 macOS 下落到 ~/Library/Application Support", () => {
    const root = cliRootForPlatform(sandbox);
    if (process.platform === "darwin") {
      assert.equal(
        evidencePathForRoot(root),
        path.join(
          sandbox,
          "Library",
          "Application Support",
          "Tuvis",
          "CodexOrdinaryNativeDev",
          "evidence-v1.json"
        )
      );
    } else {
      assert.equal(
        evidencePathForRoot(root),
        path.join(sandbox, "Tuvis", "CodexOrdinaryNativeDev", "evidence-v1.json")
      );
    }
  });
});
