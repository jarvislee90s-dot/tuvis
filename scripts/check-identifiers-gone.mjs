// #129：取代 2026-10-06-remote-gate-zero-exemption.md Step 7 和验收表第 6 行的
// 人工 grep。检查全部 **Git 跟踪的源码**，不靠目录白名单；不是 Windows 编译的替代品。
import { execFileSync } from "node:child_process";
import { lstatSync, readFileSync, realpathSync } from "node:fs";
import path from "node:path";

const suffix = /\.(?:rs|[cm]?[jt]s|[jt]sx)$/i;
const scope = ".rs,.js,.jsx,.mjs,.cjs,.ts,.tsx,.mts,.cts";
const defaultRules = "scripts/retired-identifiers.json";
const usage =
  "用法：node scripts/check-identifiers-gone.mjs (--ref <commit> | --worktree) [--rules <本地文件>]";
const utf8 = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true });

function fail(message) {
  throw new Error(message);
}

function parseArgs(args) {
  const options = {};
  for (let i = 0; i < args.length; i++) {
    const arg = args[i];
    if (arg === "--worktree" && !options.worktree) options.worktree = true;
    else if ((arg === "--ref" || arg === "--rules") && !options[arg.slice(2)]) {
      const value = args[++i];
      if (!value || value.startsWith("-")) fail(usage);
      options[arg.slice(2)] = value;
    } else fail(usage);
  }
  if (!!options.ref === !!options.worktree) fail(usage);
  return options;
}

function git(cwd, args, options = {}) {
  // 精确提交证明不允许本地 replace refs 改写该 SHA 对应的提交、树或 blob。
  return execFileSync("git", ["--no-replace-objects", ...args], {
    cwd,
    stdio: ["pipe", "pipe", "pipe"],
    maxBuffer: 64 * 1024 * 1024,
    ...options,
  });
}

function loadRules(bytes) {
  const { identifiers, exceptions } = JSON.parse(utf8.decode(bytes));
  const validText = (s) => typeof s === "string" && s.trim().length > 0 && !/[\0\r\n]/.test(s);
  if (
    !Array.isArray(identifiers) ||
    !identifiers.length ||
    !identifiers.every(validText) ||
    new Set(identifiers).size !== identifiers.length ||
    !Array.isArray(exceptions)
  ) {
    fail("规则要求非空且唯一的 identifiers 数组及 exceptions 数组");
  }
  const lookup = new Map();
  for (const e of exceptions) {
    if (
      !e ||
      !validText(e.path) ||
      e.path.split("/").some((p) => ["", ".", ".."].includes(p)) ||
      !suffix.test(e.path) ||
      !validText(e.line) ||
      !/^\s*\/\//.test(e.line) ||
      !identifiers.some((id) => e.line.includes(id)) ||
      e.count !== 1 ||
      !validText(e.reason)
    ) {
      fail("每项例外必须是精确源码路径 + 单行完整 // 注释 + count: 1 + 原因");
    }
    const key = JSON.stringify([e.path, e.line]);
    if (lookup.has(key)) fail("重复的例外：" + e.path);
    lookup.set(key, { ...e, used: false });
  }
  return { identifiers, lookup };
}

function fileEntries(repo, sha) {
  const tree = !!sha;
  const args = tree ? ["ls-tree", "-rlz", "--full-tree", sha] : ["ls-files", "--stage", "-z"];
  const entries = [];
  for (const record of utf8.decode(git(repo, args)).split("\0")) {
    if (!record) continue;
    const tab = record.indexOf("\t");
    if (tab < 0) fail("无效 Git 文件清单");
    const name = record.slice(tab + 1);
    if (!suffix.test(name)) continue;
    const [mode, second, third, size] = record.slice(0, tab).split(/\s+/);
    if (!/^100(644|755)$/.test(mode) || (tree ? second !== "blob" : third !== "0")) {
      fail(name + ": 不是普通源码文件，或索引存在冲突");
    }
    if (tree && !/^\d+$/.test(size)) fail(name + ": 无法读取 blob 大小");
    entries.push({ name, oid: tree ? third : second, size: Number(size) });
  }
  if (!entries.length) fail("没有受版本控制的候选源文件");
  return entries;
}

// 按总字节分批校验 tree 元数据与 blob 响应；不逐文件启动 git，也不把缺失对象当空文件。
function scanTree(repo, entries, inspect) {
  let start = 0;
  while (start < entries.length) {
    let end = start;
    let bytes = 0;
    do {
      bytes += entries[end++].size;
    } while (end < entries.length && bytes + entries[end].size <= 4 * 1024 * 1024);
    const batch = entries.slice(start, end);
    const buf = git(repo, ["cat-file", "--batch"], {
      input: batch.map((e) => e.oid + "\n").join(""),
      maxBuffer: bytes + batch.length * 128 + 1024,
    });
    let pos = 0;
    for (const { name, oid, size } of batch) {
      const newline = buf.indexOf(10, pos);
      const after = newline + 1 + size;
      if (
        newline < 0 ||
        buf.toString("ascii", pos, newline) !== oid + " blob " + size ||
        buf[after] !== 10
      ) {
        fail(name + ": blob 缺失或不完整");
      }
      inspect(name, buf.subarray(newline + 1, after));
      pos = after + 1;
    }
    if (pos !== buf.length) fail("blob 响应含未解析数据");
    start = end;
  }
}

function main() {
  const { ref, rules, worktree } = parseArgs(process.argv.slice(2));
  // git 只添加一处 LF 分隔符。路径本身可含空格/换行，不能 trim 后去扫描另一个仓库。
  const cwd = realpathSync(process.cwd());
  // 不能把调用目录的证明重定向到 hook/其他仓库继承的 Git 仓库、对象库或索引。
  const localVars = utf8
    .decode(git(cwd, ["rev-parse", "--local-env-vars"]))
    .trim()
    .split(/\r?\n/);
  const redirected = [...localVars, "GIT_NAMESPACE", "GIT_QUARANTINE_PATH"].filter(
    (key) => key !== "GIT_NO_REPLACE_OBJECTS" && process.env[key] !== undefined
  );
  if (redirected.length) fail("请清除覆盖 Git 本地上下文的环境变量：" + redirected.join(", "));
  const rootLine = utf8.decode(git(cwd, ["rev-parse", "--show-toplevel"]));
  if (!rootLine.endsWith("\n")) fail("无法确定 Git 仓库根路径");
  const rootPath = rootLine.slice(0, -1);
  if (!path.isAbsolute(rootPath)) fail("Git 仓库根不是绝对路径");
  const repo = realpathSync(rootPath);
  const relative = path.relative(repo, cwd);
  if (relative === ".." || relative.startsWith(".." + path.sep) || path.isAbsolute(relative)) {
    fail("当前目录不在解析出的 Git 仓库根内");
  }
  const sha = utf8
    .decode(git(repo, ["rev-parse", "--verify", "--end-of-options", (ref ?? "HEAD") + "^{commit}"]))
    .trim();
  const ruleBytes = rules
    ? readFileSync(rules)
    : worktree
      ? readFileSync(path.join(repo, defaultRules))
      : git(repo, ["cat-file", "blob", sha + ":" + defaultRules]);
  const { identifiers, lookup } = loadRules(ruleBytes);
  const files = fileEntries(repo, worktree ? undefined : sha);
  console.log(
    `mode=${worktree ? "worktree" : "ref"} HEAD/ref=${sha} scope=tracked:${scope} files=${files.length} rules=${rules ?? (worktree ? "worktree:" : sha + ":") + defaultRules}`
  );
  let unexpected = 0;
  let exempted = 0;
  const inspect = (name, content) => {
    let source;
    try {
      source = utf8.decode(content);
    } catch {
      fail(name + ": 无法按 UTF-8 读取");
    }
    if (!identifiers.some((id) => source.includes(id))) return;
    const lines = source.split(/\r?\n/);
    lines.forEach((line, i) => {
      const hits = identifiers.filter((id) => line.includes(id));
      if (!hits.length) return;
      const loc = name + ":" + (i + 1);
      const e = lookup.get(JSON.stringify([name, line]));
      if (e && !e.used) {
        e.used = true;
        exempted++;
        console.log(`EXEMPT ${loc} [${hits.join(", ")}] ${e.reason}`);
      } else {
        unexpected++;
        console.log(`HIT ${loc} [${hits.join(", ")}]`);
      }
    });
  };
  if (worktree) {
    for (const { name } of files) {
      const file = path.join(repo, name);
      if (realpathSync(file) !== file || !lstatSync(file).isFile())
        fail(name + ": 不是普通仓库文件");
      inspect(name, readFileSync(file));
    }
  } else scanTree(repo, files, inspect);
  console.log(`exempted=${exempted} unexpected=${unexpected}`);
  return unexpected ? 1 : 0;
}

try {
  process.exitCode = main();
} catch (error) {
  console.error("ERROR:", error.message);
  process.exitCode = 2;
}
