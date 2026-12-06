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
// 成品：`target/release/tuvis-hook-listener-<triple>[.exe]`。
//
// 本脚本在 `beforeBuildCommand` 中运行：
//   ① 解析目标三元组（Tauri 注入的 TAURI_ENV_TARGET_TRIPLE，缺省取 rustc host）；
//   ② `cargo build --release --bin tuvis-hook-listener --features hook-listener
//      --target <triple>`（cwd = src-tauri）；
//   ③ 把产物复制为 `src-tauri/target/release/tuvis-hook-listener-<triple>[.exe]`
//      （unix 补 0755）。`target/` 已 gitignore，不入库任何二进制。
//
// ## 两个容易踩的点
// - **引导自举**：helper 与主程序同属一个 Cargo package，编译 helper 也会执行
//   主程序的 build.rs，而 build.rs 会因 externalBin 目标文件尚不存在而报错。
//   故本脚本内部的 cargo 命令用 `TAURI_CONFIG` 临时清空 externalBin（仅为自举，
//   不影响随后 `tauri build` 的真实配置）；真实文件在 cargo 成功后立即暂存。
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
const RELEASE_DIR = path.join(TAURI_DIR, "target", "release");
const UNIVERSAL = "universal-apple-darwin";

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

/** cargo --target <triple> 的产物路径 */
function artifactPath(triple) {
  return path.join(TAURI_DIR, "target", triple, "release", `${BIN_NAME}${tripleSuffix(triple)}`);
}

/** 供 Tauri externalBin 消费的暂存路径（按 triple 命名） */
function stagedPath(triple) {
  return path.join(RELEASE_DIR, `${BIN_NAME}-${triple}${tripleSuffix(triple)}`);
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
  say(`构建：${cmd}（cwd=src-tauri）`);
  const result = spawnSync("cargo", args, {
    cwd: TAURI_DIR,
    stdio: "inherit",
    // 自举：helper 编译会执行主程序 build.rs，若此时 externalBin 目标文件尚不
    // 存在会直接报错；本次 cargo 临时清空 externalBin，真实文件在构建成功后暂存
    env: { ...process.env, TAURI_CONFIG: '{"bundle":{"externalBin":[]}}' },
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
  mkdirSync(RELEASE_DIR, { recursive: true });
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
