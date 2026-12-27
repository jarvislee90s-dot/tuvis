// 普通/显式专用启动矩阵测试（计划 `2026-12-10-codex-ordinary-dev-native-send.md` Task 5 Step 3）。
//
// 纪律：**只拦派发**，不启动构建或 PE。所有断言都落在
//  1) 普通入口在无/有/坏 profile 下**一律**普通启动且特性为
//     `hook-listener,windows-codex-ordinary-native-dev`；
//  2) 显式专用入口在 profile 缺失/关闭/损坏时**非零拒绝**且绝不回落普通；
//  3) 非 Windows 的参数与既有行为不变。
//
// 用法：`node --test scripts/dev-preflight.test.mjs`

import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterEach, beforeEach, describe, it } from "node:test";
import { fileURLToPath } from "node:url";

import * as preflight from "./dev-preflight.mjs";
import {
  installFailDispatchForTest,
  installLaunchDispatchForTest,
  profileSourceReadCountForTest,
  runDefaultEntryForTest,
  runExplicitEntryForTest,
} from "./dev-preflight.mjs";

const ORIGINAL_PLATFORM = process.platform;
const ORIGINAL_LOCALAPPDATA = process.env.LOCALAPPDATA;

let sandbox;
let dispatch;

/** 把 process.platform 伪装为 win32（只读属性用 defineProperty 覆盖）。 */
function forcePlatform(platform) {
  Object.defineProperty(process, "platform", {
    value: platform,
    configurable: true,
  });
}

/** 在沙箱里写入专用 profile（`%LOCALAPPDATA%/Tuvis/CodexNativeDev/profile.json`）。 */
function writeProfile(contents) {
  const dir = path.join(sandbox, "Tuvis", "CodexNativeDev");
  mkdirSync(dir, { recursive: true });
  writeFileSync(path.join(dir, "profile.json"), contents, "utf8");
}

const VALID_PROFILE = JSON.stringify({
  version: 1,
  enabled: true,
  listenIp: "127.0.0.1",
  threadId: "01a17628-1111-7def-8123-000000000001",
});

beforeEach(() => {
  sandbox = mkdtempSync(path.join(tmpdir(), "tuvis-preflight-"));
  process.env.LOCALAPPDATA = sandbox;
  dispatch = [];
  installLaunchDispatchForTest((event) => dispatch.push(event));
  // 拒绝替身：抛出携带 reason 的错误，便于断言「拒绝且不派发」。
  installFailDispatchForTest(({ reason }) => {
    throw new Error(reason);
  });
  // profile 来源读取计数清零：每个用例独立核对「普通入口零读取 profile」。
  profileSourceReadCountForTest(true);
});

afterEach(() => {
  installLaunchDispatchForTest(null);
  installFailDispatchForTest(null);
  forcePlatform(ORIGINAL_PLATFORM);
  if (ORIGINAL_LOCALAPPDATA === undefined) {
    delete process.env.LOCALAPPDATA;
  } else {
    process.env.LOCALAPPDATA = ORIGINAL_LOCALAPPDATA;
  }
  rmSync(sandbox, { recursive: true, force: true });
});

describe("普通 Windows dev 启动矩阵", () => {
  /**
   * 普通 Windows 派发事件的公共断言（Task 5 起 Windows 带 runner overlay）：
   * 形态 / 特性精确，argv = 基础参数 + `-c <真实存在的 overlay>`。
   */
  function assertWin32NormalDispatch() {
    assert.equal(dispatch.length, 1);
    const entry = dispatch[0];
    assert.equal(entry.mode, "normal");
    assert.equal(entry.features, "hook-listener,windows-codex-ordinary-native-dev");
    assert.deepEqual(entry.argv.slice(0, 5), [
      "exec",
      "tauri",
      "dev",
      "--features",
      "hook-listener,windows-codex-ordinary-native-dev",
    ]);
    assert.equal(entry.argv.length, 7, "Windows 必须带一对 -c overlay");
    assert.equal(entry.argv[5], "-c");
    assert.ok(existsSync(entry.argv[6]), "runner overlay 必须真实存在");
  }

  it("无专用 profile 时普通启动并携带普通原生特性", async () => {
    forcePlatform("win32");
    await runDefaultEntryForTest();
    assertWin32NormalDispatch();
  });

  it("存在**合法**专用 profile 时普通入口仍普通启动（不消费 profile 跳专用）", async () => {
    forcePlatform("win32");
    writeProfile(VALID_PROFILE);
    await runDefaultEntryForTest();
    assertWin32NormalDispatch();
  });

  it("存在**损坏**专用 profile 时普通入口仍普通启动（不因它失败）", async () => {
    forcePlatform("win32");
    writeProfile("{ not json");
    await runDefaultEntryForTest();
    assertWin32NormalDispatch();
  });

  it("profile 合法但 enabled:false 时普通启动", async () => {
    forcePlatform("win32");
    writeProfile(
      JSON.stringify({
        version: 1,
        enabled: false,
        listenIp: "127.0.0.1",
        threadId: "01a17628-1111-7def-8123-000000000001",
      })
    );
    await runDefaultEntryForTest();
    assert.equal(dispatch.length, 1);
    assert.equal(dispatch[0].mode, "normal");
  });

  it("非 Windows 参数与形态不变（仍普通启动）", async () => {
    forcePlatform("darwin");
    await runDefaultEntryForTest();
    assert.equal(dispatch.length, 1);
    assert.equal(dispatch[0].mode, "normal");
  });

  it("普通 Windows 启动注入 runner overlay 且委托串行垫片（Task 5 Step 6）", async () => {
    forcePlatform("win32");
    await runDefaultEntryForTest();
    assert.equal(dispatch.length, 1);
    const entry = dispatch[0];
    assert.equal(entry.mode, "normal");
    assert.equal(entry.features, "hook-listener,windows-codex-ordinary-native-dev");
    // Windows：基础参数 + 一对 `-c <overlay>`；overlay 声明 build.runner
    // （cmd.exe + 垫片），由 Tauri 派生的 cargo 因此落到串行锁。
    assert.deepEqual(entry.argv.slice(0, 5), [
      "exec",
      "tauri",
      "dev",
      "--features",
      "hook-listener,windows-codex-ordinary-native-dev",
    ]);
    assert.equal(entry.argv.length, 7);
    assert.equal(entry.argv[5], "-c");
    const overlay = JSON.parse(readFileSync(entry.argv[6], "utf8"));
    // 实机形态（2026-12-12 现场日志 + 垫片参数日志）：Tauri 把 cargo 子命令插在
    // runner.cmd 与 runner.args **之间**，`cmd.exe` 会吞掉该位置的 `run`。
    // 因此 overlay 用 `cmd:"cmd.exe"` + `args:["/d","/c", <垫片>]`，
    // 由垫片把「首参不是子命令」归一化为 `run`（见 tauri-cargo-runner.sh）。
    assert.equal(overlay.build.runner.cmd, "cmd.exe");
    const args = overlay.build.runner.args;
    assert.equal(args.length, 3, "args 必须是 /d /c <垫片>");
    assert.equal(args[0], "/d");
    assert.equal(args[1], "/c");
    assert.ok(
      String(args[2]).includes("tauri-cargo-runner.cmd"),
      "args[2] 必须是 tauri-cargo-runner.cmd 垫片"
    );
  });
});

describe("显式专用入口", () => {
  it("合法 profile ⇒ 专用启动", () => {
    forcePlatform("win32");
    writeProfile(VALID_PROFILE);
    runExplicitEntryForTest();
    assert.deepEqual(dispatch, [{ mode: "dedicated" }]);
  });

  it("profile 缺失 ⇒ 非零拒绝且不回落普通", () => {
    forcePlatform("win32");
    assert.throws(() => runExplicitEntryForTest(), /codex_native_dev_profile_requested_but_absent/);
    assert.deepEqual(dispatch, [], "拒绝时不得派发任何启动");
  });

  it("profile 合法关闭 ⇒ 非零拒绝且不回落普通", () => {
    forcePlatform("win32");
    writeProfile(
      JSON.stringify({
        version: 1,
        enabled: false,
        listenIp: "127.0.0.1",
        threadId: "01a17628-1111-7def-8123-000000000001",
      })
    );
    assert.throws(() => runExplicitEntryForTest(), /codex_native_dev_profile_not_enabled/);
    assert.deepEqual(dispatch, []);
  });

  it("profile 损坏 ⇒ 非零拒绝且不回落普通", () => {
    forcePlatform("win32");
    writeProfile("{ not json");
    assert.throws(() => runExplicitEntryForTest(), /.+/);
    assert.deepEqual(dispatch, []);
  });

  it("非 Windows ⇒ 拒绝专用入口", () => {
    forcePlatform("darwin");
    assert.throws(() => runExplicitEntryForTest(), /codex_native_dev_unsupported_platform/);
    assert.deepEqual(dispatch, []);
  });
});

// =============================================================================
// P0-3（计划 Task 1）：非 Windows 普通启动不得带 Windows 特性。
//
// 回归原因（2026-12-12 修复前）：替身派发只收到 `{mode, features}`，没有完整
// `argv`，且非 Windows 也硬编码 Windows 特性串（`compile_error!` 直接拒绝）。
// 以下断言精确到完整 argv 与最终 `--features` 值（不用 `includes` 模糊断言）。
// =============================================================================

describe("普通启动参数矩阵（P0-3）", () => {
  const WINDOWS_FEATURES = "hook-listener,windows-codex-ordinary-native-dev";
  const MACOS_FEATURES = "hook-listener,codex-ordinary-native-dev";
  const NON_WINDOWS_FEATURES = "hook-listener";

  /**
   * 普通入口最终派发参数的公共断言：
   *  - 恰好一次 normal 派发（不会出现 dedicated）；
   *  - `features` 与 `--features` 的值都与期望完整特征串严格相等；
   *  - 完整 argv 逐字等于 `["exec","tauri","dev","--features",<features>]`
   *    （Task 1 阶段不带 overlay：`-c` / `--config` 均不得出现）；
   *  - 普通入口**零读取**专用 profile（非 Windows 尤其不得读）。
   */
  /**
   * 普通入口最终派发参数的公共断言（Task 5 契约）：
   *  - 恰好一次 normal 派发（不会出现 dedicated）；
   *  - `features` 与 `--features` 的值都与期望完整特征串严格相等；
   *  - **Windows**：argv = 基础参数 + `-c <临时 overlay>`（进程局部 runner 覆盖），
   *    且 overlay 文件确实存在并声明 `build.runner`（委托串行垫片）；
   *  - **非 Windows**：argv 恰好等于基础参数（不带 `-c` / `--config`）；
   *  - 普通入口**零读取**专用 profile。
   */
  function assertNormalArgv(expectedFeatures) {
    assert.equal(dispatch.length, 1);
    const entry = dispatch[0];
    assert.equal(entry.mode, "normal");
    assert.equal(entry.features, expectedFeatures);
    const base = ["exec", "tauri", "dev", "--features", expectedFeatures];
    if (expectedFeatures === WINDOWS_FEATURES) {
      // Windows：基础参数 + `-c <overlay>`（恰好一对）。
      assert.deepEqual(entry.argv.slice(0, base.length), base);
      assert.equal(entry.argv.length, base.length + 2, "Windows 必须带一对 -c overlay");
      assert.equal(entry.argv[base.length], "-c");
      const overlayPath = entry.argv[base.length + 1];
      assert.ok(overlayPath && existsSync(overlayPath), "runner overlay 必须真实存在");
      const overlay = JSON.parse(readFileSync(overlayPath, "utf8"));
      assert.ok(overlay?.build?.runner?.cmd, "overlay 必须声明 build.runner.cmd（委托串行垫片）");
      const runnerArgs = overlay?.build?.runner?.args ?? [];
      assert.ok(
        runnerArgs.some((arg) => String(arg).includes("tauri-cargo-runner.cmd")),
        "overlay 的 runner.args 必须指向 tauri-cargo-runner.cmd 垫片"
      );
    } else {
      assert.deepEqual(entry.argv, base);
      assert.equal(
        entry.argv.filter((arg) => arg === "-c" || arg === "--config").length,
        0,
        "非 Windows 不得注入 Windows overlay"
      );
    }
    if (expectedFeatures !== WINDOWS_FEATURES) {
      assert.ok(!entry.argv.includes(WINDOWS_FEATURES), "非 Windows argv 不得含 Windows 特性串");
    }
    assert.equal(
      profileSourceReadCountForTest(),
      0,
      "普通入口不得读取专用 profile（无论平台/三态）"
    );
  }

  it("普通 dev 构建手机资源、监听器，双端另构建专用审批程序，不登记或启动", async () => {
    for (const platform of ["win32", "darwin", "linux"]) {
      forcePlatform(platform);
      await runDefaultEntryForTest();
      const plan = dispatch.pop();
      const calls = [];
      const exit = preflight.runNormalDevBuilds(plan, (command, args, options) => {
        calls.push({ command, args, options });
        return { status: 0 };
      });
      assert.equal(exit, 0);
      assert.deepEqual(
        calls.map(({ command, args }) => [command, args]),
        [
          ["pnpm", ["build:mobile"]],
          [
            "cargo",
            [
              "build",
              "--locked",
              "--manifest-path",
              "src-tauri/Cargo.toml",
              "--bin",
              "tuvis-hook-listener",
              ...(platform === "linux" ? [] : ["--bin", "tuvis-agy-approval"]),
              "--features",
              platform === "linux" ? "hook-listener" : "hook-listener,agy-approval-helper",
            ],
          ],
        ]
      );
      assert.equal(calls[1].options.cwd, path.resolve(import.meta.dirname, ".."));
      assert.equal(calls[1].options.shell, false);
      assert.equal(calls[1].options.env.CARGO_BUILD_JOBS, "1");
    }
  });

  it("普通 dev 的移动资源或监听器构建失败时返回退出码，不继续启动", async () => {
    await runDefaultEntryForTest();
    const plan = dispatch[0];
    const mobileOnly = [];
    assert.equal(
      preflight.runNormalDevBuilds(plan, (cmd) => {
        mobileOnly.push(cmd);
        return { status: 7 };
      }),
      7
    );
    assert.deepEqual(mobileOnly, ["pnpm"]);
    for (const [helperStatus, expected] of [
      [11, 11],
      [null, 1],
    ]) {
      const commands = [];
      assert.equal(
        preflight.runNormalDevBuilds(plan, (cmd) => {
          commands.push(cmd);
          return { status: cmd === "pnpm" ? 0 : helperStatus };
        }),
        expected
      );
      assert.deepEqual(commands, ["pnpm", "cargo"]);
    }
  });

  it("win32 无 profile：argv 以 exec/tauri/dev 开头，--features 后恰好一次为完整 Windows 特性串，无 -c/--config", async () => {
    forcePlatform("win32");
    await runDefaultEntryForTest();
    assertNormalArgv(WINDOWS_FEATURES);
  });

  it("win32 合法 profile：普通入口仍 normal 且 argv 特性串精确、无 -c/--config、不转 dedicated", async () => {
    forcePlatform("win32");
    writeProfile(VALID_PROFILE);
    await runDefaultEntryForTest();
    assertNormalArgv(WINDOWS_FEATURES);
  });

  it("win32 损坏 profile：普通入口仍 normal 且不因 profile 失败、argv 特性串精确、无 -c/--config、不转 dedicated", async () => {
    forcePlatform("win32");
    writeProfile("{ not json");
    await runDefaultEntryForTest();
    assertNormalArgv(WINDOWS_FEATURES);
  });

  it("darwin 无 profile：features 与 --features 值恰为 hook-listener,codex-ordinary-native-dev，Windows 特性串出现 0 次，无 -c/--config", async () => {
    forcePlatform("darwin");
    await runDefaultEntryForTest();
    assertNormalArgv(MACOS_FEATURES);
  });

  it("darwin 合法 profile：普通入口仍 normal 且 features 恰为 hook-listener,codex-ordinary-native-dev，Windows 特性串出现 0 次，无 -c/--config", async () => {
    forcePlatform("darwin");
    writeProfile(VALID_PROFILE);
    await runDefaultEntryForTest();
    assertNormalArgv(MACOS_FEATURES);
  });

  it("darwin 损坏 profile：普通入口仍 normal 且不因 profile 失败，features 恰为 hook-listener,codex-ordinary-native-dev，Windows 特性串出现 0 次，无 -c/--config", async () => {
    forcePlatform("darwin");
    writeProfile("{ not json");
    await runDefaultEntryForTest();
    assertNormalArgv(MACOS_FEATURES);
  });

  it("linux 无 profile：features 与 --features 值恰为 hook-listener，Windows 特性串出现 0 次，无 -c/--config", async () => {
    forcePlatform("linux");
    await runDefaultEntryForTest();
    assertNormalArgv(NON_WINDOWS_FEATURES);
  });

  it("linux 合法 profile：普通入口仍 normal 且 features 恰为 hook-listener，Windows 特性串出现 0 次，无 -c/--config", async () => {
    forcePlatform("linux");
    writeProfile(VALID_PROFILE);
    await runDefaultEntryForTest();
    assertNormalArgv(NON_WINDOWS_FEATURES);
  });

  it("linux 损坏 profile：普通入口仍 normal 且不因 profile 失败，features 恰为 hook-listener，Windows 特性串出现 0 次，无 -c/--config", async () => {
    forcePlatform("linux");
    writeProfile("{ not json");
    await runDefaultEntryForTest();
    assertNormalArgv(NON_WINDOWS_FEATURES);
  });

  it("win32 显式专用入口 profile 缺失：抛错、零派发且不转 normal", () => {
    forcePlatform("win32");
    assert.throws(() => runExplicitEntryForTest(), /codex_native_dev_profile_requested_but_absent/);
    assert.equal(dispatch.length, 0);
  });

  it("win32 显式专用入口 profile 损坏：抛错、零派发且不转 normal", () => {
    forcePlatform("win32");
    writeProfile("{ not json");
    assert.throws(() => runExplicitEntryForTest(), /codex_native_dev_profile_malformed/);
    assert.equal(dispatch.length, 0);
  });
});

// =============================================================================
// Task 5 Step 6：runner 垫片的**子命令归一化**（2026-12-12 实机回归锁）
//
// 实机形态：Tauri 把 cargo 子命令插在 runner.cmd 与 runner.args 之间，而
// `cmd.exe` 会把该位置的 `run` 吞掉（垫片实测只收到 flags）。因此垫片必须
// 能容忍「首参不是 cargo 子命令」并补 `run`。
// =============================================================================
describe("runner 垫片子命令归一化", () => {
  const SHIM = path.join(path.dirname(fileURLToPath(import.meta.url)), "tauri-cargo-runner.sh");

  /** 用 bash -n 只做语法校验（不执行；不触真实 cargo）。 */
  it("垫片脚本语法有效（bash -n）", () => {
    const result = spawnSync("bash", ["-n", SHIM], { encoding: "utf8" });
    assert.equal(result.status, 0, `bash -n 必须通过: ${result.stderr}`);
  });

  it("垫片包含已知 cargo 子命令白名单与 `run` 兜底", () => {
    const source = readFileSync(SHIM, "utf8");
    assert.ok(source.includes("is_cargo_subcommand"), "必须有子命令判定函数");
    // 白名单是 `run|build|test|...` 形式，逐词只断言「出现在 case 行里」。
    const caseLine =
      source.split(String.fromCharCode(10)).find((line) => line.includes("run|build|test|check")) ??
      "";
    assert.ok(caseLine.length > 0, "白名单行必须存在（run|build|test|check…）");
    for (const sub of ["run", "build", "test", "check"]) {
      assert.ok(caseLine.includes(sub), `白名单行必须包含 ${sub}`);
    }
    assert.ok(
      source.includes('subcommand="run"'),
      "首参非子命令时必须兜底为 run（cmd.exe 吞掉 run 的实机形态）"
    );
  });
});

// =============================================================================
// Task 5（计划 `2026-12-14-codex-desktop-native-control-plan.md` Step 3.5）：
// runner 垫片的**可移植性**与 overlay **临时目录清理**。
//
// 历史事故：垫片曾硬编码某台机器的绝对路径（`/e/LLMproject/...`），换机器/
// 换 worktree 直接失效；又曾对已传入的 `--manifest-path` 再拼一次（cargo 报
// 重复参数）。overlay 临时目录若不清理，每次 `pnpm tauri:dev` 都在 %TEMP%
// 留一个 `tuvis-runner-*`（历史上累积过 151 个）。
// =============================================================================
describe("Task 5 · runner 垫片可移植性与 overlay 清理", () => {
  const SHIM = path.join(path.dirname(fileURLToPath(import.meta.url)), "tauri-cargo-runner.sh");
  const PREFLIGHT = path.join(path.dirname(fileURLToPath(import.meta.url)), "dev-preflight.mjs");

  it("垫片不含硬编码机器路径（盘符绝对路径 / 用户 home）", () => {
    const source = readFileSync(SHIM, "utf8");
    // 允许的唯一形式是从脚本自身位置推导（TUVIS_WORKSPACE_ROOT 或 BASH_SOURCE）。
    const forbidden = [
      /[\s"'=:/][A-Za-z]:[\\/](?:LLMproject|Users|home)[\\/]/,
      /\/e\/LLMproject\//i,
    ];
    for (const pattern of forbidden) {
      assert.ok(!pattern.test(source), `垫片不得硬编码机器路径（命中 ${pattern}）`);
    }
    assert.ok(
      source.includes("TUVIS_WORKSPACE_ROOT") || source.includes("BASH_SOURCE"),
      "工作区根必须来自环境变量或脚本自身位置推导"
    );
  });

  it("垫片只在缺少 --manifest-path 时才补（不重复拼）", () => {
    const source = readFileSync(SHIM, "utf8");
    assert.ok(source.includes("has_manifest"), "必须有 --manifest-path 存在性检测");
    // 检测逻辑必须覆盖 `--manifest-path X` 与 `--manifest-path=X` 两种形态。
    assert.ok(
      source.includes("--manifest-path|--manifest-path=*"),
      "检测必须同时覆盖空格分隔与等号形态"
    );
    assert.ok(/if\s*\[\s*"\$has_manifest"\s*-eq\s*1\s*\]/.test(source), "已存在时必须跳过补参数");
  });

  it("dev-preflight 注册了 overlay 临时目录的退出清理钩子", () => {
    const source = readFileSync(PREFLIGHT, "utf8");
    assert.ok(
      source.includes("rmSync(path.dirname(plan.overlay)"),
      "退出时必须递归删除 overlay 所在临时目录"
    );
    for (const hook of ['process.once("exit"', 'process.once("SIGINT"', 'process.once("SIGTERM"']) {
      assert.ok(source.includes(hook), `必须注册 ${hook} 清理钩子`);
    }
    assert.ok(source.includes("onExit: cleanupOverlay"), "子进程退出回调同样必须清理 overlay");
  });
});
