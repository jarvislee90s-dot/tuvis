#!/usr/bin/env node
// =============================================================================
// prepare-hook-helper.mjs —— 为 Tauri 打包暂存 tuvis-hook-listener（B2.2）
// =============================================================================
//
// ## 为什么需要它
// macOS 正式包必须随包分发 `tuvis-hook-listener`（Claude Hook 直启 helper，
// 完整保留 AskUserQuestion 的 tool_name / tool_input 富载荷）。该 helper 是
// Cargo `[[bin]]`，挂在 `required-features = ["hook-listener"]` 门上，默认构建
// 不产出；而 release 配置 overlay（`src-tauri/tauri.release.conf.json`）声明的
// `bundle.externalBin` 要求构建前就存在按目标三元组命名的成品：
// `<tauri.conf 同目录>/target/release/tuvis-hook-listener-<triple>[.exe]`。
//
// 本脚本在 `beforeBuildCommand` 中运行：
//   ① 解析目标三元组（Tauri 注入的 TAURI_ENV_TARGET_TRIPLE，缺省取 rustc host）；
//   ② `cargo build --release --bin tuvis-hook-listener --features hook-listener
//      --target <triple> --message-format=json-render-diagnostics`（cwd = src-tauri）；
//   ③ 从 cargo 的 compiler-artifact 消息里读**本次构建产出的**可执行文件绝对路径
//      （不猜 target 目录：CARGO_TARGET_DIR / build.target-dir / .cargo 配置全部
//      由 cargo 自己决定，避免旧件或找不到），复制为
//      `src-tauri/target/release/tuvis-hook-listener-<triple>[.exe]`（unix 补 0755）。
//      `target/` 已 gitignore，不入库任何二进制。
//
// ## 两个容易踩的点
// - **引导自举**：helper 与主程序同属一个 Cargo package，编译 helper 也会执行
//   主程序的 build.rs；若调用方 TAURI_CONFIG 里带 release overlay 的
//   `bundle.externalBin`，build.rs 会因目标文件尚不存在而报错。故本脚本在自举
//   cargo 时把现有 TAURI_CONFIG 解析后**只把 `bundle.externalBin` 置空**（保留其他
//   补丁）再传入；真实文件在 cargo 成功后立即暂存。未设置 TAURI_CONFIG 时补一个
//   仅含该空字段的 JSON；**设置为空字符串/空白或非法 JSON 时明确非零退出**。
// - **macOS universal 包**：Tauri 以 `universal-apple-darwin` 为目标时，per-arch
//   cargo 构建（build.rs）各需 `-aarch64-apple-darwin` / `-x86_64-apple-darwin`
//   文件，最终打包又需要 lipo 合成的 `-universal-apple-darwin`。三者都产出，
//   CI release.yml 的 universal 构建链路才不会断。
// =============================================================================
import { execFileSync, spawnSync } from "node:child_process";
import { chmodSync, copyFileSync, existsSync, mkdirSync } from "node:fs";
import path from "node:path";

const ROOT = path.resolve(import.meta.dirname, "..");
const TAURI_DIR = path.join(ROOT, "src-tauri");
const BIN_NAME = "tuvis-hook-listener";
const UNIVERSAL = "universal-apple-darwin";
/** externalBin 消费路径（tauri.release.conf.json 声明的 `target/release/...`） */
const STAGE_DIR = path.join(TAURI_DIR, "target", "release");

const say = (msg) => console.log(`[prepare-hook-helper] ${msg}`);
const fail = (msg) => {
  console.error(`[prepare-hook-helper] ❌ ${msg}`);
  process.exit(1);
};

/** 当前 rustc 的 host triple（Tauri 未注入 TAURI_ENV_TARGET_TRIPLE 时的回退） */
function hostTriple() {
  let out;
  try {
    out = execFileSync("rustc", ["-vV"], { encoding: "utf8" });
  } catch (error) {
    fail(`无法执行 rustc -vV：${error.message}`);
  }
  const line = out.split("\n").find((l) => l.startsWith("host:"));
  if (!line) fail("rustc -vV 输出中缺少 host 行");
  return line.replace("host:", "").trim();
}

const tripleSuffix = (triple) => (triple.includes("windows") ? ".exe" : "");

/**
 * 自举用环境：保留调用者 TAURI_CONFIG 的其他补丁，仅把 bundle.externalBin 置空。
 * - 未设置 → 补一个仅含空 externalBin 的 JSON；
 * - 设置为空/空白字符串、非法 JSON、或 bundle 不是对象 → 明确报错退出（不静默覆盖）。
 */
function bootstrapEnv() {
  const current = process.env.TAURI_CONFIG;
  if (current === undefined) {
    return { ...process.env, TAURI_CONFIG: JSON.stringify({ bundle: { externalBin: [] } }) };
  }
  if (current.trim() === "") {
    fail("现有 TAURI_CONFIG 为空字符串；请 unset 该变量或提供合法 JSON");
  }
  let parsed;
  try {
    parsed = JSON.parse(current);
  } catch (error) {
    fail(`现有 TAURI_CONFIG 不是合法 JSON，拒绝覆盖：${error.message}`);
  }
  if (parsed === null || typeof parsed !== "object" || Array.isArray(parsed)) {
    fail("现有 TAURI_CONFIG 必须是 JSON 对象，拒绝覆盖");
  }
  const bundle = parsed.bundle;
  if (
    bundle !== undefined &&
    (bundle === null || typeof bundle !== "object" || Array.isArray(bundle))
  ) {
    fail("现有 TAURI_CONFIG.bundle 必须是 JSON 对象，拒绝覆盖");
  }
  parsed.bundle = { ...(bundle ?? {}), externalBin: [] };
  return { ...process.env, TAURI_CONFIG: JSON.stringify(parsed) };
}

/**
 * 从 cargo `--message-format=json-render-diagnostics` 的 stdout 提取本 bin 产物路径。
 * 只认 `reason=compiler-artifact` 且 `target.name=BIN_NAME` 的 `executable` 绝对路径；
 * 找不到即失败（不猜 target 目录，避免旧件）。
 */
function artifactFromCargoJson(stdout) {
  let executable = null;
  for (const line of stdout.split("\n")) {
    const trimmed = line.trim();
    if (!trimmed.startsWith("{")) continue;
    let message;
    try {
      message = JSON.parse(trimmed);
    } catch {
      continue;
    }
    const target = message.target;
    if (
      message.reason === "compiler-artifact" &&
      target &&
      target.name === BIN_NAME &&
      Array.isArray(target.kind) &&
      target.kind.includes("bin") &&
      typeof message.executable === "string"
    ) {
      executable = message.executable;
    }
  }
  return executable;
}

/** 编译单个 triple 的 helper，返回 cargo 报出的本次可执行文件路径 */
function buildHelper(triple) {
  const args = [
    "build",
    "--release",
    "--bin",
    BIN_NAME,
    "--features",
    "hook-listener",
    "--target",
    triple,
    "--message-format=json-render-diagnostics",
  ];
  const cmd = `cargo ${args.join(" ")}`;
  say(`构建：${cmd}（cwd=src-tauri）`);
  const result = spawnSync("cargo", args, {
    cwd: TAURI_DIR,
    // stderr 继承（Compiling/诊断照常可见），stdout 收 JSON 消息用于取件
    stdio: ["ignore", "pipe", "inherit"],
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
    env: bootstrapEnv(),
  });
  if (result.error) {
    fail(`无法执行 ${cmd}：${result.error.message}`);
  }
  if (result.status !== 0) {
    fail(`${cmd} 失败（exit ${result.status}）`);
  }
  const executable = artifactFromCargoJson(result.stdout ?? "");
  if (!executable || !existsSync(executable)) {
    fail(`${cmd} 未在 cargo 消息中报告 ${BIN_NAME} 可执行文件（或文件不存在）`);
  }
  return executable;
}

/** 把 cargo 报告的产物复制为 externalBin 期望的 triple 命名文件（unix 补可执行位） */
function stageHelper(src, triple) {
  mkdirSync(STAGE_DIR, { recursive: true });
  const dest = path.join(STAGE_DIR, `${BIN_NAME}-${triple}${tripleSuffix(triple)}`);
  copyFileSync(src, dest);
  if (!triple.includes("windows")) {
    chmodSync(dest, 0o755);
  }
  say(`暂存：${path.relative(ROOT, dest)}（源：${src}）`);
  return dest;
}

/** macOS universal：lipo 合成三分之三（打包器要 universal 名，per-arch 名留给 build.rs） */
function lipoUniversal(staged) {
  if (process.platform !== "darwin") {
    fail("universal-apple-darwin 目标只能在 macOS 上构建");
  }
  const dest = path.join(STAGE_DIR, `${BIN_NAME}-${UNIVERSAL}`);
  const result = spawnSync("lipo", ["-create", ...staged, "-output", dest], {
    stdio: "inherit",
  });
  if (result.error || result.status !== 0) {
    fail(
      `lipo 合成失败（${result.error?.message ?? `exit ${result.status}`}）；` +
        `请确认已安装 x86_64-apple-darwin / aarch64-apple-darwin target`
    );
  }
  chmodSync(dest, 0o755);
  say(`暂存（universal）：${path.relative(ROOT, dest)}`);
}

const requested = process.env.TAURI_ENV_TARGET_TRIPLE?.trim() || hostTriple();
say(`目标三元组：${requested}`);

if (requested === UNIVERSAL) {
  const staged = ["aarch64-apple-darwin", "x86_64-apple-darwin"].map((triple) =>
    stageHelper(buildHelper(triple), triple)
  );
  lipoUniversal(staged);
} else {
  stageHelper(buildHelper(requested), requested);
}

say("完成");
