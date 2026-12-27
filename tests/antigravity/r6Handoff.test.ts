import { createHash } from "node:crypto";
import { describe, expect, it } from "vitest";
import { checkManifest, checkEvidence, type Evidence } from "./r6Handoff";

const sha = (s: string) => createHash("sha256").update(s).digest("hex");
const head = "a".repeat(40);
const files = { "src/a.ts": sha("old"), "tests/新.ts": sha("new") };
const candidate = sha(JSON.stringify(files));
const expected = { head, files, modified: ["src/a.ts"], untracked: ["tests/新.ts"], symlinks: [] };
const manifest = {
  head,
  files,
  modified: expected.modified,
  untracked: expected.untracked,
  sourceHash: candidate,
};

describe("agy_r6_t15_01_manifest", () => {
  it("完整包与独立来源一致", () => expect(checkManifest(manifest, expected)).toEqual([]));
  it("按 Python 紧凑 UTF-8 摘要保留空格、分解字符、数字键与非 BMP 码点", () => {
    const sample = {
      head,
      files: {
        "中 文/🧪.ts": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "中 文/﨎.ts": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        "é.ts": "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc",
        "10": "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd",
        "2": "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
      },
      modified: [],
      untracked: [],
      sourceHash: "efd06d4519f05866d75173618ed46e09c4d342dd393081e8fdedd024d5b0eec0",
    };
    expect(checkManifest(sample, { ...sample, symlinks: [] })).toEqual([]);
  });
  const wrong = { ...files, "src/a.ts": sha("other") };
  const partial = { "src/a.ts": files["src/a.ts"] };
  it.each([
    [
      "漏未跟踪源码并重算摘要",
      { files: partial, sourceHash: sha(JSON.stringify(partial)), untracked: [] },
    ],
    ["漏未跟踪清单", { untracked: [] }],
    ["遗漏 tracked 修改", { modified: [] }],
    ["错误 HEAD", { head: "b".repeat(40) }],
    ["摘要不符", { sourceHash: sha("wrong") }],
    ["内容不符", { files: wrong, sourceHash: sha(JSON.stringify(wrong)) }],
  ] as const)("%s", (_, change) =>
    expect(checkManifest({ ...manifest, ...change }, expected)).not.toEqual([])
  );
  it.each([
    "../escape",
    "a/../b",
    "/root",
    "C:/root",
    "a\\b",
    "a//b",
    "./file",
    "A.ts",
    "a.ts.",
    "NUL.ts",
    "a.ts/file",
  ])("拒绝路径别名或越界 %s", (path) => {
    const paths = Object.fromEntries(
      Object.entries({ "a.ts": sha("first"), [path]: sha("bad") }).sort()
    );
    const packet = {
      head,
      files: paths,
      sourceHash: sha(JSON.stringify(paths)),
      modified: [],
      untracked: [],
    };
    expect(checkManifest(packet, { ...packet, symlinks: [] })).not.toEqual([]);
  });
  it("拒绝独立遍历发现的软链", () =>
    expect(checkManifest(manifest, { ...expected, symlinks: ["src"] })).not.toEqual([]));
});

const scope = {
  candidate,
  platform: "windows",
  launch: "usual",
  host: "cli",
  channel: "native",
  version: "v1/v1",
  target: "A",
  turn: "turn-2",
  operation: "send",
  build: "dev",
  action: "id-1",
} as const;
const send = {
  scope,
  phonePaired: true,
  userConfirmed: true,
  clicks: 1,
  posts: 1,
  registrations: 1,
  handoffs: 1,
  clients: 1,
  officialInputs: 1,
  answers: 1,
  originalVisible: true,
  phoneReadback: true,
  siblingDelta: 0,
  otherDelta: 0,
  newSessions: 0,
  clientExited: true,
};
const review = { reviewer: "r", verdict: "pass" } as const;
const row: Evidence = {
  ...scope,
  caseId: "TC-15-03",
  decisionIds: ["D19"],
  contractIds: ["AC-13"],
  taskId: "T15",
  fixture: "live",
  command: "phone-click",
  result: "human",
  reason: "observed",
  artifact: "log/sample",
  worker: "w",
  verifier: "v",
  specReview: review,
  qualityReview: review,
  stage: "G2",
  observation: send,
};

describe("agy_r6_t15_02_signoff", () => {
  it.each([
    ["仅交叉编译", { fixture: "cross-build" }],
    ["复审人缺失", { qualityReview: { ...review, reviewer: "" } }],
    ["无独立复审", { specReview: null }],
    ["质量复审未通过", { qualityReview: { ...review, verdict: "failed" } }],
    ["本人复审的尾部空白", { specReview: { ...review, reviewer: "w " } }],
    ["自己签收", { verifier: row.worker }],
    ["仅 G1a", { stage: "G1a" }],
    ["仅 G1b", { stage: "G1b" }],
    ["缺真人确认", { observation: { ...send, userConfirmed: false } }],
    ["异平台", { platform: "macos" }],
  ] as const)("%s", (_, change) =>
    expect(checkEvidence({ ...row, ...change }, candidate)).not.toEqual([])
  );
  const untested: Evidence = {
    ...scope,
    target: null,
    turn: null,
    action: null,
    caseId: "TC-15-02",
    taskId: "T15",
    contractIds: ["AC-13"],
    decisionIds: ["D22"],
    fixture: "live",
    stage: "G2",
    worker: "w",
    result: "untested",
    reason: "not-run",
    command: null,
    artifact: null,
    verifier: null,
    specReview: null,
    qualityReview: null,
  };
  const failure = {
    last: "paired",
    first: "peer",
    unverified: ["delivery"],
    possiblySubmitted: true,
    next: "check-original-action",
  };
  it("未验不虚构目标、执行、签字和失败事实", () => {
    expect(checkEvidence(untested, candidate)).toEqual([]);
  });
  it.each([
    ["验证人", { verifier: "v" }],
    ["规格通过", { specReview: review }],
    ["质量通过", { qualityReview: review }],
    ["失败事实", { failure }],
    ["实收观察", { observation: send }],
    ["命令", { command: "check" }],
    ["证明", { artifact: "log/sample" }],
    ["实收原因", { reason: "observed" }],
    ["真人结论", { result: "human" }],
    ["旧候选", { candidate: sha("old") }],
  ] as const)("未验拒绝混入%s", (_, change) => {
    expect(checkEvidence({ ...untested, ...change }, candidate)).not.toEqual([]);
  });
  const blocked: Evidence = { ...untested, result: "blocked", reason: "awaiting-authorization" };
  it("允许独立登记受阻，不能混入失败详情或实收", () => {
    expect(checkEvidence(blocked, candidate)).toEqual([]);
    expect(
      checkEvidence({ ...blocked, command: "preflight", artifact: "log/preflight" }, candidate)
    ).toEqual([]);
    expect(checkEvidence({ ...blocked, observation: send }, candidate)).not.toEqual([]);
    expect(checkEvidence({ ...blocked, failure }, candidate)).not.toEqual([]);
  });
  it("红灯有复现记录，缺失证据或返回步骤时拒绝", () => {
    const failed: Evidence = {
      ...untested,
      ...scope,
      result: "failed",
      reason: "missing-peer",
      command: "check-peer",
      artifact: "log/check",
      failure,
    };
    expect(checkEvidence(failed, candidate)).toEqual([]);
    expect(checkEvidence({ ...failed, artifact: "" }, candidate)).not.toEqual([]);
    expect(checkEvidence({ ...failed, failure: { ...failure, next: "" } }, candidate)).not.toEqual(
      []
    );
  });
  it("只登记交叉编译自动化通过", () => {
    const automated: Evidence = {
      ...untested,
      result: "automation",
      fixture: "cross-build",
      command: "check",
      artifact: "log/build",
      reason: "compiled",
      verifier: "v",
      specReview: review,
      qualityReview: review,
    };
    expect(checkEvidence(automated, candidate)).toEqual([]);
  });
});

describe("agy_r6_t15_03_product_claims", () => {
  it("本次原窗实收", () => expect(checkEvidence(row, candidate)).toEqual([]));
  it.each([
    ["本机页面可达", { phonePaired: false }],
    ["有票无 POST", { posts: 0 }],
    ["无登记", { registrations: 0 }],
    ["原窗未显示", { originalVisible: false }],
    ["旁窗也新增", { siblingDelta: 1 }],
    ["其他窗口未知", { otherDelta: undefined }],
    ["临时端未退出", { clientExited: false }],
    ["无正式输入", { officialInputs: 0 }],
    ["重复输入", { officialInputs: 2 }],
    ["手机未读回", { phoneReadback: false }],
    ["裸命令冒充惯常入口", { scope: { ...scope, launch: "bare" } }],
    ["不同候选拼接", { scope: { ...scope, candidate: sha("old") } }],
    ["其他目标", { scope: { ...scope, target: "B" } }],
    ["不同回合", { scope: { ...scope, turn: "old" } }],
    ["其他动作", { scope: { ...scope, action: "old" } }],
    ["不同版本", { scope: { ...scope, version: "v2/v1" } }],
  ] as const)("%s", (_, change) =>
    expect(checkEvidence({ ...row, observation: { ...send, ...change } }, candidate)).not.toEqual(
      []
    )
  );
  it("终端兼容证据不能代签原生", () =>
    expect(checkEvidence({ ...row, channel: "terminal" }, candidate)).not.toEqual([]));
  it("App 不可发", () => {
    const app = { ...scope, host: "app" as const };
    expect(
      checkEvidence({ ...row, ...app, observation: { ...send, scope: app } }, candidate)
    ).not.toEqual([]);
  });
  it("已弹卡缺公开契约不能签收", () => {
    const prompt = { ...scope, operation: "reject" as const, channel: "prompt" as const };
    const observation = {
      scope: prompt,
      phonePaired: true,
      userConfirmed: true,
      clicks: 1,
      siblingDelta: 0,
      otherDelta: 0,
      forwarded: true,
      formalDecision: "reject" as const,
      hostEffect: "denied" as const,
    };
    const signed = { ...row, ...prompt, stage: "prompt", observation };
    expect(checkEvidence(signed, candidate)).not.toEqual([]);
    expect(
      checkEvidence(
        { ...signed, observation: { ...observation, publicContract: "contract/sample" } },
        candidate
      )
    ).toEqual([]);
  });
  it("只转交审批不能签成生效", () => {
    const approval = { ...scope, operation: "approve" as const, channel: "pre-tool" as const };
    const observation = {
      scope: approval,
      phonePaired: true,
      userConfirmed: true,
      clicks: 1,
      siblingDelta: 0,
      otherDelta: 0,
      forwarded: true,
      formalDecision: "approve" as const,
      hostEffect: "allowed" as const,
      restored: true,
    };
    const signed = { ...row, ...approval, stage: "AP-08" as const, observation };
    expect(checkEvidence(signed, candidate)).toEqual([]);
    expect(checkEvidence({ ...signed, channel: "prompt" }, candidate)).not.toEqual([]);
    expect(checkEvidence({ ...signed, operation: "reject" }, candidate)).not.toEqual([]);
    expect(
      checkEvidence(
        { ...signed, observation: { ...observation, formalDecision: undefined } },
        candidate
      )
    ).not.toEqual([]);
  });
});
