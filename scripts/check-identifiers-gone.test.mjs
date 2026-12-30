// #129：测试在临时仓库内执行；不修改开发者的源码、索引或分支。
import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

const checker = fileURLToPath(new URL("./check-identifiers-gone.mjs", import.meta.url));
const rulesFile = "scripts/retired-identifiers.json";
const old = "retiredFixtureValue";
const baseRules = { identifiers: [old], exceptions: [] };
const exact = "  // 旧名称：" + old;
const entry = { path: "src/old.rs", line: exact, count: 1, reason: "保留的迁移历史" };

function fixture(t, parent = tmpdir()) {
  const cwd = mkdtempSync(path.join(parent, "retired-identifiers-"));
  t.after(() => rmSync(cwd, { recursive: true, force: true }));
  // 即使从 Git hook / 外层测试仓库调用，也只能创建和操作本夹具自己的 Git 状态。
  const env = Object.fromEntries(
    Object.entries(process.env).filter(([key]) => !/^GIT_/i.test(key))
  );
  env.GIT_CONFIG_NOSYSTEM = "1";
  env.GIT_CONFIG_GLOBAL = path.join(cwd, ".git", "unused-global-config");
  const git = (...args) => execFileSync("git", args, { cwd, env, encoding: "utf8" }).trim();
  const write = (name, content) => {
    mkdirSync(path.dirname(path.join(cwd, name)), { recursive: true });
    writeFileSync(path.join(cwd, name), content);
  };
  const rules = (r) => write(rulesFile, JSON.stringify(r));
  const commit = () => {
    git("add", "-A");
    git(
      "-c",
      "user.name=Fixture",
      "-c",
      "user.email=test@example.invalid",
      "-c",
      "commit.gpgsign=false",
      "commit",
      "-qm",
      "fixture"
    );
    return git("rev-parse", "HEAD");
  };
  const run = (expected, ...args) => {
    const r = spawnSync(process.execPath, [checker, ...args], { cwd, env, encoding: "utf8" });
    const out = r.stdout + r.stderr;
    assert.equal(r.status, expected, out);
    return out;
  };
  git("init", "-q", "--template=");
  rules(baseRules);
  write("src/keep.rs", "fn keep() {}\n");
  return { cwd, env, git, write, rules, commit, run };
}

test("提交证明包括 Windows、build.rs、新目录和全部 JS/TS 后缀，不误扫历史文档", (t) => {
  const f = fixture(t);
  const paths = [
    "src-tauri/tests/win.rs",
    "src-tauri/build.rs",
    "src-tauri/benches/check.rs",
    "src-tauri/examples/demo.rs",
    "tests/ui.test.tsx",
    "scripts/task.mjs",
    ...["js", "jsx", "ts", "mts", "cts", "cjs"].map((ext) => "全新 目录/worker." + ext),
  ];
  for (const name of paths) f.write(name, "// 第一行\n" + old + "\n");
  f.write("docs/history.md", old);
  const sha = f.commit();
  const out = f.run(1, "--ref", sha);
  for (const name of paths) assert.ok(out.includes(name + ":2"), out);
  assert.ok(out.includes(sha), out);
  assert.ok(out.includes("files=" + (paths.length + 1)), out);
  assert.ok(out.includes("unexpected=" + paths.length), out);
  assert.ok(!out.includes("history.md"), out);
});

test("只豁免指定路径内一条整行历史注释；复制、代码、重复和追加文本都报出", (t) => {
  const f = fixture(t);
  f.rules({ ...baseRules, exceptions: [entry] });
  f.write(entry.path, exact + "\r\n");
  f.commit();
  assert.match(f.run(0, "--ref", "HEAD"), /exempted=1.*unexpected=0/);
  f.write(entry.path, [exact, exact, "let " + old + " = 1;", exact + " appended", ""].join("\n"));
  f.write("src/copy.rs", exact);
  f.commit();
  const out = f.run(1, "--ref", "HEAD");
  for (const loc of ["src/old.rs:2", "src/old.rs:3", "src/old.rs:4", "src/copy.rs:1"]) {
    assert.ok(out.includes(loc), out);
  }
  assert.match(out, /exempted=1.*unexpected=4/);
});

test("工作树读索引内路径的磁盘字节；提交与规则都可固定，另可显式使用当前规则", (t) => {
  const f = fixture(t);
  const baseline = f.commit();
  f.write("src/keep.rs", old);
  f.write("untracked/new.ts", old);
  const out = f.run(1, "--worktree");
  assert.ok(out.includes("src/keep.rs:1") && !out.includes("new.ts:1"), out);
  f.git("add", "untracked/new.ts");
  assert.ok(f.run(1, "--worktree").includes("untracked/new.ts:1"));
  f.rules({ ...baseRules, identifiers: ["notPresent"] });
  assert.match(f.run(0, "--ref", baseline), /files=1/);
  assert.match(f.run(0, "--worktree"), /files=2/);
  const newer = f.commit();
  f.rules(baseRules);
  assert.match(f.run(0, "--ref", newer), /unexpected=0/);
  assert.match(f.run(1, "--ref", newer, "--rules", rulesFile), /unexpected=2/);
});

test("输入、空范围、无法读取、非法 UTF-8 均为错误 (2)，绝不冒充零命中", (t) => {
  const f = fixture(t);
  f.commit();
  for (const args of [
    [],
    ["--ref"],
    ["--ref", "--help"],
    ["--ref", "no-such-ref"],
    ["--worktree", "--ref", "HEAD"],
    ["--ref", "HEAD", "--rules", "missing.json"],
  ]) {
    f.run(2, ...args);
  }
  for (const r of [
    {},
    { ...baseRules, identifiers: [] },
    { ...baseRules, exceptions: [{ ...entry, count: 2 }] },
    { ...baseRules, exceptions: [{ ...entry, line: old }] },
    { ...baseRules, exceptions: [{ ...entry, reason: " " }] },
  ]) {
    f.rules(r);
    f.run(2, "--worktree");
  }
  f.rules(baseRules);
  f.write("src/keep.rs", Buffer.from([0xff]));
  f.run(2, "--worktree");
  f.commit();
  f.run(2, "--ref", "HEAD");
  rmSync(path.join(f.cwd, "src/keep.rs"));
  assert.ok(f.run(2, "--worktree").includes("src/keep.rs"));
  f.git("add", "-u");
  f.run(2, "--worktree");
  f.commit();
  f.run(2, "--ref", "HEAD");
  rmSync(path.join(f.cwd, ".git"), { recursive: true });
  f.run(2, "--worktree");
});

test("符号链接不算已扫描：拒绝引用仓库外的文件", { skip: process.platform === "win32" }, (t) => {
  const f = fixture(t);
  const outside = mkdtempSync(path.join(tmpdir(), "retired-identifiers-outside-"));
  t.after(() => rmSync(outside, { recursive: true, force: true }));
  writeFileSync(path.join(outside, "keep.rs"), "fn safe() {}");
  f.commit();
  rmSync(path.join(f.cwd, "src"), { recursive: true });
  symlinkSync(outside, path.join(f.cwd, "src"));
  f.run(2, "--worktree");
  rmSync(path.join(f.cwd, "src"));
  mkdirSync(path.join(f.cwd, "src"));
  symlinkSync(path.join(outside, "keep.rs"), path.join(f.cwd, "src/keep.rs"));
  f.commit();
  f.run(2, "--ref", "HEAD");
});

test("缺失的 Git blob 不是‘无匹配’", (t) => {
  const f = fixture(t);
  f.commit();
  const oid = f.git("rev-parse", "HEAD:src/keep.rs");
  const loose = path.join(f.cwd, ".git/objects", oid.slice(0, 2), oid.slice(2));
  // 读一次，确保本夹具构造了真正的本地 loose blob。
  assert.ok(readFileSync(loose).length > 0);
  rmSync(loose);
  f.run(2, "--ref", "HEAD");
});

test("提交证明不受 Git 本地对象替换影响：commit、tree、源码 blob、规则 blob", (t) => {
  const f = fixture(t);
  f.write("src/keep.rs", old + "\n");
  const original = f.commit();
  const originalTree = f.git("rev-parse", original + "^{tree}");
  const originalSource = f.git("rev-parse", original + ":src/keep.rs");
  const originalRules = f.git("rev-parse", original + ":" + rulesFile);
  f.write("src/keep.rs", "fn safe() {}\n");
  f.rules({ ...baseRules, identifiers: ["notPresent"] });
  const clean = f.commit();
  const cleanTree = f.git("rev-parse", clean + "^{tree}");
  const cleanSource = f.git("rev-parse", clean + ":src/keep.rs");
  const cleanRules = f.git("rev-parse", clean + ":" + rulesFile);
  assert.match(f.run(1, "--ref", original), /src\/keep.rs:1/);
  assert.match(f.run(0, "--ref", clean), /unexpected=0/);
  for (const [oid, replacement] of [
    [original, clean],
    [originalTree, cleanTree],
    [originalSource, cleanSource],
    [originalRules, cleanRules],
  ]) {
    f.git("replace", oid, replacement);
    const out = f.run(1, "--ref", original);
    assert.ok(out.includes(original) && out.includes("src/keep.rs:1"), out);
    f.git("replace", "-d", oid);
  }
});

test(
  "仓库路径末尾的空格属于路径，不可换成同名的干净邻居仓库",
  { skip: process.platform === "win32" },
  (t) => {
    const f = fixture(t);
    const sibling = f.cwd + " ";
    mkdirSync(sibling);
    t.after(() => rmSync(sibling, { recursive: true, force: true }));
    f.commit();
    execFileSync("git", ["clone", "-q", "--template=", f.cwd, sibling], { env: f.env });
    writeFileSync(path.join(sibling, "src/keep.rs"), old + "\n");
    execFileSync(
      "git",
      [
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=test@example.invalid",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "-qam",
        "different repository",
      ],
      { cwd: sibling, env: f.env }
    );
    const sha = execFileSync("git", ["rev-parse", "HEAD"], {
      cwd: sibling,
      env: f.env,
      encoding: "utf8",
    }).trim();
    for (const args of [["--worktree"], ["--ref", "HEAD"]]) {
      const r = spawnSync(process.execPath, [checker, ...args], {
        cwd: sibling,
        env: f.env,
        encoding: "utf8",
      });
      assert.equal(r.status, 1, r.stdout + r.stderr);
      assert.ok(r.stdout.includes(sha) && r.stdout.includes("src/keep.rs:1"), r.stdout);
    }
  }
);

test("测试进程继承外层 Git 上下文时，夹具不得暂存、提交或执行外层 hook", (t) => {
  const outer = fixture(t);
  outer.commit();
  outer.write("src/keep.rs", "fn changed() {}\n");
  outer.write("staged.ts", "const staged = true;");
  outer.git("add", "staged.ts");
  const head = outer.git("rev-parse", "HEAD");
  const status = outer.git("status", "--porcelain=v1");
  const index = readFileSync(path.join(outer.cwd, ".git/index"));
  const hooks = path.join(outer.cwd, ".git/hooks-probe");
  mkdirSync(hooks);
  const beforeSource = readFileSync(path.join(outer.cwd, "src/keep.rs"));
  const beforeStaged = readFileSync(path.join(outer.cwd, "staged.ts"));
  const hookMarker = path.join(outer.cwd, "hook-ran");
  writeFileSync(
    path.join(hooks, "pre-commit"),
    "#!/bin/sh\ntouch '" + hookMarker.replaceAll("'", "'\\''") + "'\n",
    { mode: 0o755 }
  );
  const nestedEnv = { ...process.env };
  delete nestedEnv.NODE_TEST_CONTEXT;
  const r = spawnSync(
    process.execPath,
    ["--test", "--test-name-pattern=提交证明包括 Windows", fileURLToPath(import.meta.url)],
    {
      cwd: outer.cwd,
      encoding: "utf8",
      env: {
        ...nestedEnv,
        GIT_DIR: path.join(outer.cwd, ".git"),
        GIT_WORK_TREE: outer.cwd,
        GIT_INDEX_FILE: path.join(outer.cwd, ".git/index"),
        GIT_CONFIG_COUNT: "1",
        GIT_CONFIG_KEY_0: "core.hooksPath",
        GIT_CONFIG_VALUE_0: hooks,
      },
    }
  );
  assert.equal(outer.git("rev-parse", "HEAD"), head, "外层 HEAD 被改变");
  assert.equal(outer.git("status", "--porcelain=v1"), status, "外层改动被破坏");
  assert.deepEqual(readFileSync(path.join(outer.cwd, ".git/index")), index, "外层索引被改变");
  assert.deepEqual(readFileSync(path.join(outer.cwd, "src/keep.rs")), beforeSource);
  assert.deepEqual(readFileSync(path.join(outer.cwd, "staged.ts")), beforeStaged);
  assert.throws(() => readFileSync(hookMarker), { code: "ENOENT" });
  assert.equal(r.status, 0, r.stdout + r.stderr);
  assert.match(r.stdout, /提交证明包括 Windows/);
});

test("调用者的 Git 环境不允许把内层仓库的证明重定向到外层仓库", (t) => {
  const outer = fixture(t);
  outer.commit();
  const inner = fixture(t, outer.cwd);
  inner.write("src/keep.rs", old + "\n");
  const sha = inner.commit();
  assert.ok(inner.run(1, "--ref", "HEAD").includes(sha));
  for (const args of [["--worktree"], ["--ref", "HEAD"]]) {
    const r = spawnSync(process.execPath, [checker, ...args], {
      cwd: inner.cwd,
      encoding: "utf8",
      env: {
        ...inner.env,
        GIT_DIR: path.join(outer.cwd, ".git"),
        GIT_WORK_TREE: outer.cwd,
        GIT_INDEX_FILE: path.join(outer.cwd, ".git/index"),
      },
    });
    assert.equal(r.status, 2, r.stdout + r.stderr);
  }
});
