// 只读：提交是译审人员留下的中文快照，不是机器翻译质量证明。
import { execFileSync } from "node:child_process";
import { lstatSync, readFileSync, readdirSync, realpathSync } from "node:fs";
import { devNull } from "node:os";
import path from "node:path";
import { pathToFileURL } from "node:url";

const basePath = "docs/product/manual";
// 已向用户发布的 13 个稳定入口；新章节自动纳入检查。正式下线既有章须显式审查。
const required = [
  "01-overview.md",
  "02-installation.md",
  "03-quick-start.md",
  "04-dashboard.md",
  "05-subagent-observatory.md",
  "06-notifications.md",
  "07-pet.md",
  "08-mobile-remote.md",
  "09-resources.md",
  "10-presets.md",
  "11-usage.md",
  "12-troubleshooting.md",
  "13-faq.md",
];
const mainRef = "refs/remotes/origin/main";
const mainRefspec = "refs/heads/main:" + mainRef;
const decoder = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true });
function decode(buffer) {
  return decoder.decode(buffer);
}
function text(buffer) {
  const result = decode(buffer).replaceAll("\r\n", "\n");
  if (result.includes("\0")) throw new Error("expected UTF-8 Markdown, not binary data");
  return result;
}

export function checkManualSync(root, strict = false) {
  root = realpathSync(root);
  const env = {
    ...Object.fromEntries(Object.entries(process.env).filter(([key]) => !/^GIT_/i.test(key))),
    GIT_NO_REPLACE_OBJECTS: "1",
    GIT_NO_LAZY_FETCH: "1",
    GIT_GRAFT_FILE: devNull,
    GIT_CONFIG_NOSYSTEM: "1",
    GIT_CONFIG_GLOBAL: devNull,
  };
  function git(...args) {
    return execFileSync("git", args, {
      cwd: root,
      env,
      stdio: ["ignore", "pipe", "pipe"],
      maxBuffer: 32 * 1024 * 1024,
    });
  }
  const query = (...args) => decode(git(...args)).trim();
  if (realpathSync(query("rev-parse", "--show-toplevel")) !== root)
    throw new Error("run from the Git worktree root");
  if (query("rev-parse", "--is-shallow-repository") !== "false")
    throw new Error("shallow Git history; run git fetch --unshallow origin " + mainRefspec);
  let main;
  try {
    main = query("show-ref", "--verify", "--hash", mainRef);
  } catch (error) {
    throw new Error("cannot resolve " + mainRef + "; run git fetch origin " + mainRefspec, {
      cause: error,
    });
  }
  if (query("cat-file", "-t", main) !== "commit") throw new Error(mainRef + " is not a commit");
  const head = query("show-ref", "--head", "--verify", "--hash", "HEAD");
  const common = query("merge-base", head, main);

  function chapterPath(lang, name) {
    return basePath + "/" + lang + "/" + name;
  }
  const names = new Set(required);
  function safeName(name) {
    if (!name || /[/\\\p{Cc}]/u.test(name))
      throw new Error("invalid manual chapter path: " + JSON.stringify(name));
    return name;
  }
  // 纳入分支共同基线与 HEAD：成对删除也不能通过空集合检查。新增章按文件名自动发现。
  function tree(commit, lang) {
    const prefix = basePath + "/" + lang + "/";
    const entries = new Map();
    for (const row of decode(git("ls-tree", "-rz", "--full-tree", commit, "--", prefix))
      .split("\0")
      .filter(Boolean)) {
      const separator = row.indexOf("\t");
      const filename = row.slice(separator + 1);
      if (!filename.endsWith(".md")) continue;
      const name = safeName(filename.slice(prefix.length));
      const [mode, type, oid] = row.slice(0, separator).split(" ");
      if (!filename.startsWith(prefix) || type !== "blob" || !/^100(644|755)$/.test(mode))
        throw new Error("not a regular chapter: " + filename);
      entries.set(name, oid);
    }
    return entries;
  }
  for (const lang of ["zh", "en"]) {
    const dir = path.join(root, basePath, lang);
    for (const segment of ["docs", "docs/product", basePath, basePath + "/" + lang]) {
      if (!lstatSync(path.join(root, segment)).isDirectory())
        throw new Error("expected real directory: " + segment);
    }
    for (const entry of readdirSync(dir, { withFileTypes: true, encoding: "buffer" })) {
      const name = decode(entry.name);
      if (entry.isDirectory())
        throw new Error("chapters must be directly under " + dir + ": " + JSON.stringify(name));
      if (name.endsWith(".md")) names.add(safeName(name));
    }
    for (const commit of new Set([common, head]))
      for (const name of tree(commit, lang).keys()) names.add(name);
  }
  const sources = new Map();
  function reviewedSource(stamp, name) {
    if (!sources.has(stamp)) {
      if (stamp.length !== head.length || query("cat-file", "-t", stamp) !== "commit")
        throw new Error("stamp is not a full commit ID");
      for (const [tip, hint] of [
        [
          main,
          "origin/main; land the Chinese revision first, then git fetch origin " + mainRefspec,
        ],
        [head, "HEAD; integrate the landed Chinese revision into this checkout"],
      ]) {
        try {
          git("merge-base", "--is-ancestor", stamp, tip);
        } catch (error) {
          if (error.status !== 1) throw error;
          throw new Error("source " + stamp + " is not an ancestor of " + hint, { cause: error });
        }
      }
      sources.set(stamp, tree(stamp, "zh"));
    }
    const blob = sources.get(stamp).get(name);
    if (!blob) throw new Error("no regular same-name Chinese chapter at " + stamp);
    return text(git("cat-file", "blob", blob));
  }
  function readChapter(lang, name) {
    const filename = path.join(root, chapterPath(lang, name));
    if (!lstatSync(filename).isFile()) throw new Error("expected regular file: " + filename);
    const value = text(readFileSync(filename));
    const body = value
      .replace(/^\[tuvis-manual-source\]:[^\n]*$/gim, "")
      .replace(/<!--[\s\S]*?-->/g, "")
      .split("\n");
    if (!/^# \S/.test(body[0]) || !body.slice(1).join("\n").trim())
      throw new Error("missing opening title or chapter body: " + filename);
    return value;
  }
  const counts = { synced: 0, drifted: 0, unverified: 0, invalid: 0 };
  for (const name of [...names].sort()) {
    try {
      const current = readChapter("zh", name);
      const en = readChapter("en", name);
      const markers = en.match(/<!--\s*synced-with\b/gi) ?? [];
      const definitions = en.match(/^\[tuvis-manual-source\]:/gim) ?? [];
      if (!markers.length && !definitions.length) {
        counts.unverified++;
        console.log(
          "UNVERIFIED " +
            name +
            " — review against a landed Chinese revision before adding its stamp."
        );
        continue;
      }
      const stamp =
        /^\[tuvis-manual-source\]: # \(<!-- synced-with: ([0-9a-f]{40}|[0-9a-f]{64}) -->\)$/.exec(
          en.split("\n")[1]
        )?.[1];
      if (!stamp || markers.length !== 1 || definitions.length !== 1)
        throw new Error(
          "expected one complete invisible source definition directly after the H1 (see docs/operations/RELEASE.md)"
        );
      if (/Full English version is in progress/i.test(en))
        throw new Error("translation is still marked as a placeholder");
      const original = reviewedSource(stamp, name);
      if (original !== current) {
        counts.drifted++;
        console.log(
          "DRIFTED " +
            name +
            " — Chinese source changed; review git diff " +
            stamp +
            " -- " +
            (/^[a-zA-Z0-9_.-]+$/.test(name) ? chapterPath("zh", name) : basePath + "/zh")
        );
      } else counts.synced++;
    } catch (error) {
      counts.invalid++;
      console.error("INVALID " + name + " — " + error.message);
    }
  }
  console.log(
    "Manual: " +
      Object.entries(counts)
        .map(([key, n]) => n + " " + key)
        .join(", ")
  );
  return !counts.invalid && (!strict || (!counts.drifted && !counts.unverified));
}
if (process.argv[1] && import.meta.url === pathToFileURL(path.resolve(process.argv[1])).href) {
  try {
    const args = process.argv.slice(2);
    if (args.length && !(args.length === 1 && args[0] === "--strict"))
      throw new Error("usage: node scripts/check-manual-sync.mjs [--strict]");
    if (!checkManualSync(process.cwd(), args.length === 1)) process.exitCode = 1;
  } catch (error) {
    console.error("Manual check failed: " + error.message);
    process.exitCode = 1;
  }
}
