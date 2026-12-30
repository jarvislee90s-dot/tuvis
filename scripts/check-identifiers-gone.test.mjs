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

function fixture(t) {
  const cwd = mkdtempSync(path.join(tmpdir(), "retired-identifiers-"));
  t.after(() => rmSync(cwd, { recursive: true, force: true }));
  const git = (...args) => execFileSync("git", args, { cwd, encoding: "utf8" }).trim();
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
    const r = spawnSync(process.execPath, [checker, ...args], { cwd, encoding: "utf8" });
    const out = r.stdout + r.stderr;
    assert.equal(r.status, expected, out);
    return out;
  };
  git("init", "-q");
  rules(baseRules);
  write("src/keep.rs", "fn keep() {}\n");
  return { cwd, git, write, rules, commit, run };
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
