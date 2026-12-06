#!/usr/bin/env node
// =============================================================================
// prepare-hook-helper.mjs —— 为 Tauri 打包暂存 tuvis-hook-listener（B2.2）
// =============================================================================
//
// ## 为什么需要它
// macOS 正式包必须随包分发 `tuvis-hook-listener`（Claude Hook 直启 helper，
// 完整保留 AskUserQuestion 的 tool_name / tool_input 富载荷）。该 helper 是
// Cargo `[[bin]]`，挂在 `required-features = ["hook-listener"]` 门上，默认构建
// 不产出；而 Tauri 的 `bundle.externalBin` 要求构建前就存在按目标三元组命名的
// 成品：`<tauri.conf 同目录>/target/release/tuvis-hook-listener-<triple>[.exe]`。
//
// 本脚本在 `beforeBuildCommand` 中运行：
//   ① 解析目标三元组（Tauri 注入的 TAURI_ENV_TARGET_TRIPLE，缺省取 rustc host）；
//   ② `cargo build --release --bin tuvis-hook-listener --features hook-listener
//      --target <triple>`（cwd = src-tauri）；
//   ③ 从**实际 cargo 输出目录**取件（尊重 CARGO_TARGET_DIR），复制为
//      `src-tauri/target/release/tuvis-hook-listener-<triple>[.exe]`（unix 补 0755）。
//      `target/` 已 gitignore，不入库任何二进制。
//
// ## 三个容易踩的点
// - **引导自举**：helper 与主程序同属一个 Cargo package，编译 helper 也会执行
//   主程序的 build.rs，而 build.rs 会因 externalBin 目标文件尚不存在而报错。
//   故本脚本内部的 cargo 命令把调用者现有 TAURI_CONFIG 中的
//   `bundle.externalBin` 单独置空（保留其他补丁）后再传入；真实文件在 cargo
//   成功后立即暂存。
// - **CARGO_TARGET_DIR**：打包/构建可能把 cargo 产物放到自定义目录；取件必须
//   从实际输出根（`$CARGO_TARGET_DIR` 或 `src-tauri/target`）下的
//   `<triple>/release/` 读取，不能写死 `src-tauri/target`（否则会拿到旧件或
//   找不到）。externalBin 的暂存目标仍固定为 `src-tauri/target/release/`——
//   那是 tauri.conf.json 里声明的路径，与 cargo 输出目录无关。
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

/**
 * cargo 实际输出根：CARGO_TARGET_DIR（相对路径按 cargo cwd=src-tauri 解析）优先，
 * 否则 src-tauri/target
 */
function targetRoot() {
  const configured = process.env.CARGO_TARGET_DIR?.trim();
  return configured ? path.resolve(TAURI_DIR, configured) : path.join(TAURI_DIR, "target");
}

const TARGET_ROOT = targetRoot();
/** externalBin 消费路径（tauri.conf.json 声明的 `target/release/...`，固定 src-tauri 下） */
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

/** cargo --target <triple> 的产物路径（实际输出根下） */
function artifactPath(triple) {
  return path.join(TARGET_ROOT, triple, "release", `${BIN_NAME}${tripleSuffix(triple)}`);
}

/** 供 Tauri externalBin 消费的暂存路径（按 triple 命名） */
function stagedPath(triple) {
  return path.join(STAGE_DIR, `${BIN_NAME}-${triple}${tripleSuffix(triple)}`);
}

/**
 * 自举用环境：保留调用者 TAURI_CONFIG 的其他补丁，仅把 bundle.externalBin 置空。
 * TAURI_CONFIG 无法解析为 JSON 对象时明确报错退出（不静默覆盖用户配置）。
 */
function bootstrapEnv() {
  const current = process.env.TAURI_CONFIG;
  if (current === undefined || current.trim() === "") {
    return { ...process.env, TAURI_CONFIG: JSON.stringify({ bundle: { externalBin: [] } }) };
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

/** 编译单个 triple 的 helper 并返回 per-target 产物路径 */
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
  ];
  const cmd = `cargo ${args.join(" ")}`;
  say(`构建：${cmd}（cwd=src-tauri，target-root=${path.relative(ROOT, TARGET_ROOT)}）`);
  const result = spawnSync("cargo", args, {
    cwd: TAURI_DIR,
    stdio: "inherit",
    env: bootstrapEnv(),
  });
  if (result.error) {
    fail(`无法执行 ${cmd}：${result.error.message}`);
  }
  if (result.status !== 0) {
    fail(`${cmd} 失败（exit ${result.status}）`);
  }
  const bin = artifactPath(triple);
  if (!existsSync(bin)) {
    fail(`构建成功但产物缺失：${bin}`);
  }
  return bin;
}

/** 把产物复制为 externalBin 期望的 triple 命名文件（unix 补可执行位） */
function stageHelper(src, triple) {
  mkdirSync(STAGE_DIR, { recursive: true });
  const dest = stagedPath(triple);
  copyFileSync(src, dest);
  if (!triple.includes("windows")) {
    chmodSync(dest, 0o755);
  }
  say(`暂存：${path.relative(ROOT, dest)}`);
  return dest;
}

/** macOS universal：lipo 合成三分之三（打包器要 universal 名，per-arch 名留给 build.rs） */
function lipoUniversal(staged) {
  if (process.platform !== "darwin") {
    fail("universal-apple-darwin 目标只能在 macOS 上构建");
  }
  const dest = stagedPath(UNIVERSAL);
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
