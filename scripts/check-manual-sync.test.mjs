import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { devNull, tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import test from "node:test";

const source = fileURLToPath(new URL("../", import.meta.url));
const manual = "docs/product/manual";
const checker = path.join(source, "scripts/check-manual-sync.mjs");
const names = [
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
const target = names[7];
const chinese = "# 中文章\n\n正文\n";
const english = (stamp) =>
  "# Chapter\n" +
  (stamp ? "[tuvis-manual-source]: # (<!-- synced-with: " + stamp + " -->)\n" : "") +
  "\nRead this chapter.\n";

// Git hooks may export the caller's GIT_INDEX_FILE / GIT_DIR; fixture writes never use them.
function environment(home) {
  return {
    ...Object.fromEntries(
      Object.entries(process.env).filter(([k]) => !/^(GIT_|NODE_OPTIONS$)/i.test(k))
    ),
    HOME: home,
    USERPROFILE: home,
    XDG_CONFIG_HOME: home,
    GIT_CONFIG_NOSYSTEM: "1",
    GIT_CONFIG_GLOBAL: devNull,
    GIT_AUTHOR_NAME: "Fixture",
    GIT_COMMITTER_NAME: "Fixture",
    GIT_AUTHOR_EMAIL: "fixture@example.invalid",
    GIT_COMMITTER_EMAIL: "fixture@example.invalid",
  };
}
function launch(cwd, command, args, extraEnv = {}) {
  const proc = spawnSync(command, args, {
    cwd,
    env: { ...environment(cwd), ...extraEnv },
    encoding: "utf8",
    input: "",
    timeout: 15000,
  });
  if (proc.error) throw proc.error;
  return { status: proc.status, output: proc.stdout + proc.stderr };
}
function git(cwd, ...args) {
  const result = launch(cwd, "git", ["-c", "core.hooksPath=" + devNull, ...args]);
  assert.equal(result.status, 0, result.output);
  return result.output.trim();
}
function base(t) {
  const root = mkdtempSync(path.join(tmpdir(), "tuvis-manual-"));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  git(root, "init", "-q", "-b", "main", "--template=");
  const file = (lang, name = target) => path.join(root, manual, lang, name);
  for (const lang of ["zh", "en"]) {
    mkdirSync(path.dirname(file(lang)), { recursive: true });
    for (const name of names) writeFileSync(file(lang, name), lang === "zh" ? chinese : english());
  }
  const commit = () => {
    git(root, "add", "-A");
    git(root, "commit", "-qm", "fixture");
    return git(root, "rev-parse", "HEAD");
  };
  const stamp = commit();
  git(root, "update-ref", "refs/remotes/origin/main", stamp);
  for (const name of names) writeFileSync(file("en", name), english(stamp));
  commit();
  const check = (args = [], env = {}) => launch(root, process.execPath, [checker, ...args], env);
  return { root, file, stamp, commit, check };
}
function expectResult(result, status, regex) {
  assert.equal(result.status, status, result.output);
  assert.match(result.output, regex);
}
test("only the changed chapter drifts, including unstaged edits; only strict refuses", (t) => {
  const { root, file, commit, check } = base(t);
  expectResult(check(["--strict"]), 0, /13 synced/);
  writeFileSync(file("zh"), chinese + "新步骤\n");
  for (let i = 0; i < 2; i++) {
    const ordinary = check();
    expectResult(ordinary, 0, /DRIFTED 08-mobile-remote\.md/);
    assert.equal(ordinary.output.match(/^DRIFTED /gm)?.length, 1);
    expectResult(check(["--strict"]), 1, /DRIFTED 08-mobile-remote\.md/);
    if (i === 0) commit();
  }
  writeFileSync(file("zh"), chinese.replaceAll("\n", "\r\n"));
  writeFileSync(path.join(root, "other.txt"), "unrelated change");
  expectResult(check(["--strict"]), 0, /13 synced/);
  writeFileSync(file("zh"), chinese + "新步骤\n");
  const landed = commit();
  git(root, "update-ref", "refs/remotes/origin/main", landed);
  writeFileSync(file("en"), english(landed) + "New step.\n");
  expectResult(check(["--strict"]), 0, /13 synced/);
});
test("unreviewed is not synced; malformed, duplicate or misplaced stamps fail even ordinary", (t) => {
  const { file, stamp, check } = base(t);
  writeFileSync(file("en"), english());
  expectResult(check(), 0, /UNVERIFIED 08-mobile-remote/);
  expectResult(check(["--strict"]), 1, /UNVERIFIED 08-mobile-remote/);
  for (const bad of [
    "# Chapter\n<!-- synced-with: " + stamp + " -->\n\nText",
    english("main"),
    english(""),
    english(stamp) + "<!-- synced-with: " + stamp + " -->",
    english() + "<!-- synced-with: " + stamp + " -->",
  ]) {
    writeFileSync(file("en"), bad === english("") ? "# Chapter\n<!-- synced-with: -->\nBody" : bad);
    expectResult(check(), 1, /INVALID 08-mobile-remote/);
  }
});
test("rejects non-commit, unlanded feature and source not in current ancestry", (t) => {
  const { root, file, commit, check, stamp } = base(t);
  const tip = git(root, "rev-parse", "HEAD");
  const blob = git(root, "rev-parse", stamp + ":" + manual + "/zh/" + target);
  // A hex-looking ref is not the object whose ID the chapter claims.
  const invented = "1".repeat(stamp.length);
  git(root, "update-ref", "refs/heads/" + invented, stamp);
  for (const sha of [tip, blob, "0".repeat(stamp.length), invented]) {
    writeFileSync(file("en"), english(sha));
    expectResult(check(), 1, /INVALID 08-mobile-remote/);
  }
  writeFileSync(file("en"), english(stamp));
  git(root, "switch", "-qc", "sibling", stamp);
  writeFileSync(path.join(root, "new-file"), "sibling");
  const sibling = commit();
  git(root, "update-ref", "refs/remotes/origin/main", sibling);
  git(root, "switch", "-q", "main");
  writeFileSync(file("en"), english(sibling));
  expectResult(check(), 1, /INVALID 08-mobile-remote/);
});
test("missing counterpart, deleting both, new chapter with no historical source, empty translation", (t) => {
  const { file, check, stamp, commit } = base(t);
  const newName = "14-new chapter.md";
  writeFileSync(file("zh", newName), chinese);
  writeFileSync(file("en", newName), english(stamp));
  expectResult(check(), 1, /INVALID 14-new chapter/);
  rmSync(file("zh", newName));
  rmSync(file("en", newName));
  writeFileSync(
    file("en"),
    "# Title\n[tuvis-manual-source]: # (<!-- synced-with: " + stamp + " -->)\n"
  );
  expectResult(check(), 1, /INVALID 08-mobile-remote/);
  rmSync(file("en"));
  expectResult(check(), 1, /INVALID 08-mobile-remote/);
  rmSync(file("zh"));
  commit();
  expectResult(check(), 1, /INVALID 08-mobile-remote/);
});
test("never substitutes a DWIM local branch for the exact origin/main ref", (t) => {
  const { root, stamp, check } = base(t);
  git(root, "update-ref", "-d", "refs/remotes/origin/main");
  git(root, "update-ref", "refs/heads/refs/remotes/origin/main", stamp);
  expectResult(check(), 1, /origin\/main/);
});
test("a published chapter remains required after both deletions land on main; new pairs are also discovered", (t) => {
  const { root, file, stamp, commit, check } = base(t);
  const extra = "14-new pair.md";
  writeFileSync(file("zh", extra), chinese);
  writeFileSync(file("en", extra), english());
  const newTip = commit();
  git(root, "update-ref", "refs/remotes/origin/main", newTip);
  writeFileSync(file("en", extra), english(newTip));
  expectResult(check(["--strict"]), 0, /14 synced/);
  git(root, "update-ref", "refs/remotes/origin/main", stamp);
  rmSync(file("zh"));
  rmSync(file("en"));
  git(root, "update-ref", "refs/remotes/origin/main", commit());
  expectResult(check(["--strict"]), 1, /INVALID 08-mobile-remote/);
});
test("a stamped legacy translation placeholder or invalid UTF-8 cannot pass", (t) => {
  const { file, stamp, check } = base(t);
  writeFileSync(
    file("en"),
    english(stamp) +
      "> 📝 Full English version is in progress — the Chinese page has the complete content."
  );
  expectResult(check(), 1, /INVALID 08-mobile-remote/);
  writeFileSync(file("en"), Buffer.concat([Buffer.from(english(stamp)), Buffer.from([0xff])]));
  expectResult(check(), 1, /INVALID 08-mobile-remote/);
});
test("refuses incomplete history, missing origin/main, and unknown CLI flags", (t) => {
  const { root, check } = base(t);
  const shallow = mkdtempSync(path.join(tmpdir(), "tuvis-manual-shallow-"));
  t.after(() => rmSync(shallow, { recursive: true, force: true }));
  git(shallow, "clone", "--depth=1", "--template=", pathToFileURL(root).href, ".");
  for (const args of [[], ["--strict"]]) {
    expectResult(
      launch(shallow, process.execPath, [checker, ...args]),
      1,
      /git fetch --unshallow origin/
    );
  }
  expectResult(check(["--strct"]), 1, /usage/i);
  git(root, "update-ref", "-d", "refs/remotes/origin/main");
  for (const args of [[], ["--strict"]]) {
    expectResult(check(args), 1, /git fetch origin refs\/heads\/main:refs\/remotes\/origin\/main/);
  }
});
// Use a real local remote and tracking ref; no network, synthetic origin/main or tag.
test("only a fetched, landed source can certify the second phase; cached evidence works offline", (t) => {
  const upstream = base(t);
  const root = mkdtempSync(path.join(tmpdir(), "tuvis-manual-translator-"));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  git(root, "clone", "--template=", pathToFileURL(upstream.root).href, ".");
  const check = (args = []) => launch(root, process.execPath, [checker, ...args]);
  const src = path.join(root, manual, "zh", target);
  const en = path.join(root, manual, "en", target);
  writeFileSync(src, chinese + "待复核的新说明\n");
  writeFileSync(en, english(upstream.stamp) + "New instructions.\n");
  git(root, "commit", "-qam", "reviewed bilingual draft; keep existing stamp");
  const pending = git(root, "rev-parse", "HEAD");
  expectResult(check(), 0, /DRIFTED 08-mobile-remote/);
  expectResult(check(["--strict"]), 1, /DRIFTED 08-mobile-remote/);
  writeFileSync(en, english(pending) + "New instructions.\n");
  const unpublished = /INVALID 08-mobile-remote[^\n]*origin\/main[^\n]*fetch/i;
  for (const args of [[], ["--strict"]]) expectResult(check(args), 1, unpublished);
  // Land the exact Chinese source in the temporary upstream's main.
  git(upstream.root, "pull", "--ff-only", pathToFileURL(root).href, "main");
  expectResult(check(["--strict"]), 1, unpublished); // cached tracking ref is still old
  git(root, "fetch", "origin", "refs/heads/main:refs/remotes/origin/main");
  // Unreachable URL: a complete cached checkout must work without any fetch.
  git(root, "remote", "set-url", "origin", pathToFileURL(path.join(root, "offline")).href);
  for (const args of [[], ["--strict"]]) expectResult(check(args), 0, /13 synced, 0 drifted/);
});
test("replacement refs do not substitute source bytes; caller Git environment does not select a different checkout", (t) => {
  const { root, file, stamp, check } = base(t);
  const other = base(t);
  writeFileSync(file("zh"), chinese + "drift\n");
  const oldBlob = git(root, "rev-parse", stamp + ":" + manual + "/zh/" + target);
  const newBlob = git(root, "hash-object", "-w", file("zh"));
  git(root, "replace", oldBlob, newBlob);
  expectResult(
    check(["--strict"], {
      GIT_DIR: path.join(other.root, ".git"),
      GIT_WORK_TREE: other.root,
      GIT_INDEX_FILE: path.join(other.root, ".git", "index"),
      GIT_CONFIG_COUNT: "1",
      GIT_CONFIG_KEY_0: "core.worktree",
      GIT_CONFIG_VALUE_0: other.root,
    }),
    1,
    /DRIFTED 08-mobile-remote/
  );
});
function installReleaseEntry(root) {
  for (const relative of [
    "scripts/release-version.mjs",
    "scripts/check-manual-sync.mjs",
    "src/i18n/locales/en.json",
    "package.json",
    "src-tauri/tauri.conf.json",
    "src-tauri/Cargo.toml",
    "src-tauri/Cargo.lock",
  ]) {
    const dest = path.join(root, relative);
    mkdirSync(path.dirname(dest), { recursive: true });
    copyFileSync(path.join(source, relative), dest);
  }
}
test("release never combines one checkout’s manual with another checkout’s Git state", (t) => {
  const a = base(t);
  const b = base(t);
  installReleaseEntry(a.root);
  a.commit();
  git(a.root, "switch", "-qc", "not-main");
  const snapshot = (r) => [
    git(r, "rev-parse", "HEAD"),
    git(r, "write-tree"),
    git(r, "tag", "--list"),
    git(r, "status", "--porcelain"),
  ];
  const before = [snapshot(a.root), snapshot(b.root)];
  const conflicting = [
    { GIT_DIR: path.join(b.root, ".git"), GIT_WORK_TREE: b.root },
    { GIT_INDEX_FILE: path.join(b.root, ".git", "index") },
    { GIT_CONFIG_COUNT: "1", GIT_CONFIG_KEY_0: "core.worktree", GIT_CONFIG_VALUE_0: b.root },
  ];
  for (const extra of conflicting) {
    const result = launch(
      a.root,
      process.execPath,
      ["scripts/release-version.mjs", "--lang", "en"],
      extra
    );
    expectResult(result, 1, /ambient Git/i);
    assert.doesNotMatch(result.output, /13 synced|choose a version/i);
    assert.deepEqual([snapshot(a.root), snapshot(b.root)], before);
  }
});
test("strict refusal at the actual release-version entry point leaves HEAD, index, version files and tags untouched", (t) => {
  const { root, file, commit } = base(t);
  installReleaseEntry(root);
  writeFileSync(file("zh"), chinese + "changed\n");
  commit();
  const snapshot = () => [
    git(root, "rev-parse", "HEAD"),
    git(root, "write-tree"),
    git(root, "tag", "--list"),
    git(root, "status", "--porcelain"),
    ...[
      "package.json",
      "src-tauri/tauri.conf.json",
      "src-tauri/Cargo.toml",
      "src-tauri/Cargo.lock",
    ].map((p) => readFileSync(path.join(root, p), "utf8")),
  ];
  const before = snapshot();
  expectResult(
    launch(root, process.execPath, ["scripts/release-version.mjs", "--lang", "en"]),
    1,
    /DRIFTED 08-mobile-remote/
  );
  assert.deepEqual(snapshot(), before);
});
