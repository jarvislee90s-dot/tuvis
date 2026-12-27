#!/usr/bin/env node
// =============================================================================
// dev-preflight.mjs —— `pnpm tauri:dev` 的**前置自检 + Windows 分流**（M2 Task 5）
// =============================================================================
//
// ## 为什么需要它（2026-10-07 事故修复）
// 用户的原话：「这个事情以后怎么不再发生？我只想弄 `pnpm tauri:dev` 就好了。」
//
// 2026-10-07 的事故链是这样的：改依赖（摘掉 `@tauri-apps/plugin-global-shortcut`）⇒ Vite 的
// 预打包依赖缓存失效并重建 ⇒ **dev server 重建后不再应答**（进程活着、状态 `U`、
// 1420 端口 IPv4/IPv6 探活全部超时）⇒ WebView 请求 `index.html` 永远不完成 ⇒ **所有窗口空白**。
// 因为 兔维斯 的窗口都是 `transparent: true`，空白看起来就是「看板是透明的」「宠物不显示」——
// 两个症状一个根因，而**根因在 dev server，不在应用代码**。
//
// ## 它做三件事（都只在**明确信号**下动手，宁可不动也不误伤）
//  ① **清掉过期的预打包缓存**：`package.json` / `pnpm-lock.yaml` 比 `node_modules/.vite` 新
//     ⇒ 依赖变过了，下次启动反正要重建（而重建期可能不响应）。直接删掉，让它干净重建。
//  ② **抢救被卡死进程占用的 1420**：端口有监听但 HTTP 探活**超时** ⇒ 那是上一轮卡死的 vite
//     （本次事故就是它），杀掉继续。**探活正常则绝不插手** —— 那种情况交给 `strictPort` 报错，
//     语义与从前一致（不会把用户正常的第二个实例悄悄干掉）。
//  ③ **Windows 专用 dev profile 三态分流**（M2 Task 5）：见下节。
//
// 平台：① 跨平台；② 只在 macOS / Linux 生效（用 `lsof`），Windows 上打印提示后跳过。
// =============================================================================
//
// ## ③ Windows profile 三态分流（M2 Task 5 · 设计 §5「默认入口后接段」）
//
// **2026-12-10 用户裁决后的实际职责**：默认入口（`--launch`）**一律普通启动**，
// 不再读取 profile 选路；profile 只由显式 `--codex-native` 入口消费——三态里只有
// 「`enabled:true` 且全部通过」进专用，「真不存在 / 合法 `enabled:false` / 任何
// 不合法」在显式入口下都**非零拒绝**，绝不降级成普通 dev。下表是显式入口的裁决表。
//
// 平台分流：专用只在 Windows；普通入口在 win32 编入
// `hook-listener,windows-codex-ordinary-native-dev`，非 Windows 只编 `hook-listener`
// （见 `normalDevLaunchPlan`，避免非 Windows 撞 `compile_error!`）。
//
// 依据 `%LOCALAPPDATA%\Tuvis\CodexNativeDev\profile.json`（v1 严格四字段：
// `version` / `enabled` / `listenIp` / `threadId`）：
//
// | 三态                        | 显式入口（`--codex-native`）裁决                            |
// | --------------------------- | ------------------------------------------------------------ |
// | **真不存在**                | **已请求启动但无 profile** → 非零拒绝                          |
// | **合法 `enabled:false`**    | **未启用** → 非零拒绝                                          |
// | **存在但不可读/格式错**     | **已声明的失败** → 输出第一拒绝层后退出                        |
// | **`enabled:true` 任何失败** | **已声明的失败** → 同上                                        |
// | **`enabled:true` 全部通过** | 专用 dev（独立监听/库/Cookie/A）                              |
//
// **纪律**：
// - 「已声明的失败」**绝不**折成「没有 profile」——那会把用户已声明的专用意图悄悄降级成
//   普通公网实例（设计 §5「不把失败当成『没有 profile』」）。
// - 普通分支**不产生第二个监听**，**不**尝试接管专用根（普通入口无 profile 只是保留原来的
//   监听、隧道、配对边界）。
// - 本文件**只做分流决策**；profile 本身不是许可——专用监听能否真正起来由 Rust 侧的
//   启动守卫（`candidate_guard::verify_windows_codex_native_dev_startup`）核验，
//   脚本与本文件都不能把环境错配变成远程写权。
// =============================================================================
import { execSync, spawn, spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { createConnection } from "node:net";
import { tmpdir } from "node:os";
import path from "node:path";

const ROOT = path.resolve(import.meta.dirname, "..");
const VITE_CACHE = path.join(ROOT, "node_modules", ".vite");
const PORT = 1420;
const PROBE_TIMEOUT_MS = 1500;

// 专用 Windows Codex Native Dev 的固定契约（与
// `src-tauri/src/remote/windows_codex_dev_runtime.rs` 同源；**不**在这里另立一套）。
const DEV_PROFILE_RELATIVE = path.join("Tuvis", "CodexNativeDev", "profile.json");
const DEV_PROFILE_MAX_BYTES = 4096;
const DEV_PROFILE_FIELDS = ["version", "enabled", "listenIp", "threadId"];
const DEV_PROFILE_VERSION = 1;

const say = (msg) => console.log(`[dev-preflight] ${msg}`);

/**
 * 启动拒绝（fail-closed）：只报步骤与 reason——不泄漏批准 ID、Cookie、票据或正文。
 *
 * 生产行为不变（打印后 `exit(1)`）。测试把 `failDispatchForTest` 换成抛错替身，
 * 以便断言「拒绝且**不派发**」，同时避免 `exit` 直接终止测试进程。
 */
let failDispatchForTest = null;

/** 安装/清除拒绝派发替身（`null` = 生产行为：打印后 exit(1)）。 */
export function installFailDispatchForTest(stub) {
  failDispatchForTest = stub;
}

const fail = (step, reason) => {
  console.error(`[dev-preflight] FAILED step=${step} reason=${reason}`);
  if (failDispatchForTest) {
    return failDispatchForTest({ step, reason });
  }
  process.exit(1);
};

/** ① 依赖变过 ⇒ 预打包缓存过期 */
function cleanStaleDepCache() {
  if (!existsSync(VITE_CACHE)) return;
  const cacheAt = statSync(VITE_CACHE).mtimeMs;
  const deps = ["package.json", "pnpm-lock.yaml"]
    .map((f) => path.join(ROOT, f))
    .filter(existsSync)
    .map((f) => ({ f: path.basename(f), at: statSync(f).mtimeMs }))
    .filter((d) => d.at > cacheAt);
  if (deps.length === 0) return;
  rmSync(VITE_CACHE, { recursive: true, force: true });
  say(
    `依赖已变更（${deps.map((d) => d.f).join(" / ")} 比预打包缓存新）→ 已清理 node_modules/.vite`
  );
}

/** 这个 PID 是不是**本仓自己的** vite（按命令行判断，避免误杀别人的软件） */
function isOurVite(pid) {
  try {
    const cmd = execSync(`ps -o command= -p ${pid}`, { encoding: "utf8" });
    return cmd.includes(ROOT) && cmd.includes("vite");
  } catch {
    return false;
  }
}

/** 本仓的 **dev app 孤儿**（`target/debug/tuvis`，含改名前的 `multi-agents-manager` 旧产物）：
 *  dev 会话被 Ctrl+C 之后它常常活下来，
 *  而它此时已经**加载不到任何页面**（dev server 没了）⇒ 所有窗口空白，且占着托盘/SQLite。
 *  只杀 dev 构建产物，**不碰** Release 安装版（路径不同）。 */
function killStaleDevApp() {
  if (process.platform === "win32") return;
  let pids;
  try {
    pids = execSync(`pgrep -f "${ROOT}/src-tauri/target/debug/(multi-agents-manager|tuvis)"`, {
      encoding: "utf8",
    }).trim();
  } catch {
    return; // pgrep 无命中即退出码 1
  }
  for (const pid of pids.split("\n").filter(Boolean)) {
    try {
      process.kill(Number(pid), "SIGKILL");
      say(`清掉上一次会话残留的 dev app（PID ${pid}，它已加载不到页面 ⇒ 窗口全空白）`);
    } catch (e) {
      say(`结束残留 dev app ${pid} 失败：${e.message}`);
    }
  }
}

/** 探活：能拿到任何 HTTP 响应字节就算「活着」；超时/拒连算「没应答」 */
function probe(host) {
  return new Promise((resolve) => {
    const sock = createConnection({ host, port: PORT });
    let done = false;
    const finish = (v) => {
      if (done) return;
      done = true;
      sock.destroy();
      resolve(v);
    };
    sock.setTimeout(PROBE_TIMEOUT_MS);
    sock.on("connect", () => sock.write("GET / HTTP/1.0\r\nHost: localhost\r\n\r\n"));
    sock.on("data", () => finish("alive"));
    sock.on("timeout", () => finish("hung"));
    sock.on("error", (e) => finish(e.code === "ECONNREFUSED" ? "free" : "hung"));
  });
}

/** ② 端口被卡死进程占用 ⇒ 杀掉（只在探活明确超时时） */
async function takeOverPort() {
  const v4 = await probe("127.0.0.1");
  const v6 = await probe("::1");
  const alive = v4 === "alive" || v6 === "alive";
  if (v4 === "free" && v6 === "free") return; // 端口没人占，直接开

  if (process.platform === "win32") {
    say(
      `${PORT} 已被占用（${alive ? "有应答" : "无应答"}）；Windows 请手动结束它（任务管理器找 node.exe）`
    );
    return;
  }
  let pids = "";
  try {
    pids = execSync(`lsof -ti tcp:${PORT} -sTCP:LISTEN`, { encoding: "utf8" }).trim();
  } catch {
    /* 查不到就当没人占 */
  }
  if (!pids) return;

  // **本仓自己的 vite：一律接管**（2026-10-07 第二次踩坑后改成这样）。
  // 原先的设计是「只杀不应答的，应答的交给 strictPort 报错」—— 结果用户撞上的是
  // **上一次会话留下的、仍在正常应答的 vite**：strictPort 只会甩一段 vite 堆栈，
  // 用户既不知道该杀谁、也看不出「这是我自己另一个终端里的会话」。
  // 现在：本仓 vite ⇒ 结束它并继续（`pnpm tauri:dev` 的语义变成「总是给你一个干净的新会话」）；
  //       不是本仓的进程 ⇒ **不动手**，打印清楚原因并让启动停下来。
  const ours = pids.split("\n").filter(Boolean).filter(isOurVite);
  const others = pids
    .split("\n")
    .filter(Boolean)
    .filter((p) => !isOurVite(p));
  if (ours.length === 0) {
    say(`${PORT} 被**别的程序**占着（PID ${others.join(", ")}），不是本仓的 dev server ⇒ 不接管。`);
    say(`请先结束它，或改端口后再跑 pnpm tauri:dev。`);
    process.exit(1);
  }
  for (const pid of ours) {
    try {
      process.kill(Number(pid), "SIGKILL");
      say(
        `接管 ${PORT}：结束上一次会话的 vite（PID ${pid}）${alive ? "（它还在应答）" : "（已无应答）"}`
      );
    } catch (e) {
      say(`结束 PID ${pid} 失败：${e.message}`);
    }
  }
  // 给内核一点时间释放监听
  await new Promise((r) => setTimeout(r, 500));
}

// =============================================================================
// ③ Windows profile 三态分流
// =============================================================================

/** profile 的三态裁决。`Declared` 才进专用；`Absent`/`Disabled` 进普通；错误即失败。 */
export const ProfileVerdict = Object.freeze({
  Absent: "absent",
  Disabled: "disabled",
  Declared: "declared",
});

/**
 * 读取并判定 Windows 专用 profile 的三态（**纯函数**，无副作用）。
 *
 * @param {{ exists: boolean, read: (() => Buffer | null) | null }} source
 *        抽象的文件来源：`exists=false` ⇒ 真不存在；`read()` 返回 `null` ⇒ 不可读。
 * @returns {{ verdict: string, reason?: string }}
 */
export function classifyWindowsProfile(source) {
  if (!source.exists) {
    return { verdict: ProfileVerdict.Absent };
  }
  let bytes;
  try {
    bytes = source.read ? source.read() : null;
  } catch {
    bytes = null;
  }
  if (bytes === null || bytes === undefined) {
    // 存在但不可读：**已声明的失败**，绝不折成「没有 profile」。
    return { verdict: "error", reason: "codex_native_dev_profile_unreadable" };
  }
  if (bytes.length > DEV_PROFILE_MAX_BYTES) {
    return { verdict: "error", reason: "codex_native_dev_profile_too_large" };
  }
  let parsed;
  try {
    parsed = JSON.parse(bytes.toString("utf8"));
  } catch {
    return { verdict: "error", reason: "codex_native_dev_profile_malformed" };
  }
  if (parsed === null || typeof parsed !== "object" || Array.isArray(parsed)) {
    return { verdict: "error", reason: "codex_native_dev_profile_not_object" };
  }
  const keys = Object.keys(parsed);
  for (const key of keys) {
    if (!DEV_PROFILE_FIELDS.includes(key)) {
      return { verdict: "error", reason: "codex_native_dev_profile_unknown_field" };
    }
  }
  for (const key of DEV_PROFILE_FIELDS) {
    if (!keys.includes(key)) {
      return { verdict: "error", reason: "codex_native_dev_profile_missing_field" };
    }
  }
  if (parsed.version !== DEV_PROFILE_VERSION) {
    return { verdict: "error", reason: "codex_native_dev_profile_unsupported_version" };
  }
  if (typeof parsed.enabled !== "boolean") {
    return { verdict: "error", reason: "codex_native_dev_profile_wrong_type" };
  }
  if (typeof parsed.listenIp !== "string" || typeof parsed.threadId !== "string") {
    return { verdict: "error", reason: "codex_native_dev_profile_wrong_type" };
  }
  if (!parsed.enabled) {
    // 合法关闭 = 未选择专用（不进入专用启动）。
    return { verdict: ProfileVerdict.Disabled };
  }
  // `enabled:true` = 已声明专用。本文件**不**核验 listenIp 所有权/批准/读者——
  // 那些是 Rust 启动守卫的职责；本文件只把「已声明」与「未选择」分开。
  return { verdict: ProfileVerdict.Declared };
}

/** 生产来源：Windows 上按 `%LOCALAPPDATA%` 固定派生 profile 路径。 */
function windowsProfileSource() {
  // 观察点（仅测试断言用）：普通入口**必须零读取**专用 profile。计数只在
  // 真正走到「定位 profile」时 +1，因此普通启动后计数必须保持 0。
  profileSourceReads += 1;
  const base = process.env.LOCALAPPDATA;
  if (!base || base.trim() === "") {
    // 没有 `%LOCALAPPDATA%` ⇒ 无法定位 profile：按「真不存在」处理（非 Windows
    // 与 Windows 上都没有 profile 时都走普通入口）。
    return { exists: false, read: null };
  }
  const file = path.join(base, DEV_PROFILE_RELATIVE);
  if (!existsSync(file)) {
    return { exists: false, read: null };
  }
  return {
    exists: true,
    read: () => readFileSync(file),
  };
}

/** 专用 profile 来源被访问的累计次数（测试断言「普通入口零读取专用 profile」）。 */
let profileSourceReads = 0;

/** 读取/清零 profile 来源访问计数（仅测试使用；生产不调用）。 */
export function profileSourceReadCountForTest(reset = false) {
  const count = profileSourceReads;
  if (reset) profileSourceReads = 0;
  return count;
}

/**
 * 固定 executable/argv 调用子进程：**原样传播退出码与 Ctrl+C**，绝不串接
 * `|| 普通 dev`（串接会把专用分支的失败悄悄降级成普通 dev）。
 *
 * @param {string} command 可执行文件（Windows 上 `.cmd` 需 `shell: true`）
 * @param {string[]} args 固定参数
 * @param {{shell?: boolean}} options
 */
function runChild(command, args, options = {}) {
  const child = spawn(command, args, {
    cwd: ROOT,
    stdio: "inherit",
    shell: options.shell === true,
    windowsHide: false,
    // 可选环境覆盖（当前用于 `CARGO_BUILD_JOBS=1` 防 rustc OOM）。
    ...(options.env ? { env: options.env } : {}),
  });
  // Ctrl+C 原样透传：Node 收到 SIGINT 时把信号转给子进程，不自行改写退出语义。
  const forward = (signal) => {
    try {
      child.kill(signal);
    } catch {
      /* 子进程已退出 */
    }
  };
  process.on("SIGINT", () => forward("SIGINT"));
  process.on("SIGTERM", () => forward("SIGTERM"));
  child.on("error", (error) => {
    console.error(`[dev-preflight] FAILED step=spawn reason=${error.code || error.message}`);
    options.onExit?.();
    process.exit(1);
  });
  child.on("exit", (code, signal) => {
    // 子进程退出（含被信号终止）时**同步**跑清理：`process.exit` 之后只剩同步代码
    // 能执行，异步钩子（`process.once("exit")` 里的 rmSync 是同步的，但 SIGTERM
    // 处理器要等事件循环）都可能来不及。
    options.onExit?.();
    if (signal) {
      process.exit(1);
    }
    process.exit(code === null ? 1 : code);
  });
  return child;
}

/** Windows 上 `pnpm` 是 `.cmd`：需要 shell 才能执行（Node ≥18.20 的 CVE-2024-27980 修复）。 */
const PNPM_SHELL = process.platform === "win32";

/**
 * Tauri `build.runner` 垫片（Windows 批处理）。
 *
 * **为什么是 `.cmd` 而不是 `bash.exe` + `args`**：Tauri v2 的 runner 调用形态
 * 实测为 `<cmd> <cargo 子命令> <runner.args...> <cargo flags...>`——cargo 子命令
 * 被插在 `cmd` 与 `args` **之间**。把脚本放进 `args` 会得到
 * `bash.exe run <脚本> --flags`，bash 去执行名为 `run` 的文件并失败
 * （2026-12-12 实机：`/usr/bin/bash: run: No such file or directory`）。
 * 因此用批处理垫片作 `cmd`、**不传 args**，由它把 `<run> <flags>` 原样转给
 * `scripts/tauri-cargo-runner.sh` → `.tmp-cargo-lock/run.sh`。
 */
const TAURI_CARGO_RUNNER_CMD = path.join(ROOT, "scripts", "tauri-cargo-runner.cmd");

/**
 * 生成**进程局部**的 Tauri runner 合并覆盖（不写真实 app 配置）。
 *
 * Tauri CLI 的 `-c` 支持把 JSON 与默认配置合并；这里只在配置里加
 * `build.runner`，让 Cargo 子进程经 Git Bash 交给串行包装器，从而满足
 * 「现场普通 `pnpm tauri:dev` 的 Cargo 必须串行化」的纪律。
 */
function writeRunnerOverlay() {
  if (process.platform !== "win32") {
    return null;
  }
  const dir = mkdtempSync(path.join(tmpdir(), "tuvis-runner-"));
  const file = path.join(dir, "tauri.runner.overlay.json");
  writeFileSync(
    file,
    JSON.stringify(
      // Tauri v2 的**实机**调用形态（2026-12-12 现场日志）：
      //   <runner.cmd> <cargo-subcommand> <runner.args...> <cargo-flags...>
      // 即 `run` 被**插在 cmd 与 args 之间**。因此 overlay 不能写成
      // `cmd:"cmd.exe", args:["/c", 垫片]`（会得到 `cmd.exe run /c 垫片 …`，
      // cmd 把 `run` 当命令名 → `error: unexpected argument`）。
      //
      // 正确做法：把 `cmd.exe /c <垫片>` 收成**单个** cmd 字符串、`args` 留空，
      // 拼出 `cmd.exe /c <垫片> run <flags>`；垫片把首参 `run` 原样转给
      // `tauri-cargo-runner.sh` → `.tmp-cargo-lock/run.sh`（同一串行锁）。
      {
        build: {
          runner: {
            cmd: "cmd.exe",
            args: ["/d", "/c", TAURI_CARGO_RUNNER_CMD],
          },
        },
      },
      null,
      2
    ),
    "utf8"
  );
  return file;
}

/**
 * 启动派发替身（仅测试使用；`null` = 真实启动）。
 *
 * 测试只**拦截派发**，不启动构建或 PE：记录实际会执行的命令/参数与形态，
 * 从而断言启动矩阵（普通/专用/非 Windows/坏 profile）。生产路径恒 `null`。
 */
let launchDispatchForTest = null;

/** 安装/清除启动派发替身（`null` 恢复真实启动）。 */
export function installLaunchDispatchForTest(stub) {
  launchDispatchForTest = stub;
}

/**
 * 正常 dev 的**唯一**启动参数对象（生产与测试消费同一份，避免只修替身）。
 *
 * 平台分流（P0-3 / macOS 接线）：
 * - Windows 普通 dev 编入 `hook-listener,windows-codex-ordinary-native-dev`；
 * - macOS 普通 dev 编入 `hook-listener,codex-ordinary-native-dev`；
 * - 其它平台只编 `hook-listener`，**不带**任何 Windows/macOS 专用特性。
 *
 * 返回的 `argv` 是**最终** `pnpm` 参数（`--features` 恰好出现一次）。
 */
export function normalDevLaunchPlan(platform = process.platform) {
  const features =
    platform === "win32"
      ? "hook-listener,windows-codex-ordinary-native-dev"
      : platform === "darwin"
        ? "hook-listener,codex-ordinary-native-dev"
        : "hook-listener";
  const argv = ["exec", "tauri", "dev", "--features", features];
  // 专用程序只随双端开发预构建，不启用审批、不安装钩子，也不改变桌面特性。
  const approval = platform === "darwin" || platform === "win32";
  // Task 5 Step 6：Windows 普通入口启用**进程局部** runner overlay，让 Tauri
  // 派生的 cargo 经 `cmd.exe /c <垫片> run <flags>` 落到 `.tmp-cargo-lock/run.sh`
  // （同一串行锁）。非 Windows 不注入（无 Windows 垫片，也不需要该锁）。
  const overlay = platform === "win32" ? writeRunnerOverlay() : null;

  if (overlay) {
    argv.push("-c", overlay);
  }
  return {
    mode: "normal",
    features,
    argv,
    overlay,
    builds: [
      { command: "pnpm", args: ["build:mobile"], shell: PNPM_SHELL },
      {
        command: "cargo",
        args: [
          "build",
          "--locked",
          "--manifest-path",
          "src-tauri/Cargo.toml",
          "--bin",
          "tuvis-hook-listener",
          ...(approval ? ["--bin", "tuvis-agy-approval"] : []),
          "--features",
          approval ? "hook-listener,agy-approval-helper" : "hook-listener",
        ],
        shell: false,
      },
    ],
  };
}

/**
 * 在普通应用启动前构建移动资源与当前 checkout 的监听器。
 * Cargo run 只启动主 bin；缺少同目录 helper 时桌面可能沿用旧安装副本。
 */
export function runNormalDevBuilds(plan, invoke = spawnSync) {
  for (const { command, args, shell } of plan.builds) {
    const result = invoke(command, args, {
      cwd: ROOT,
      stdio: "inherit",
      shell,
      env: { ...process.env, CARGO_BUILD_JOBS: "1" },
    });
    if (result.status !== 0) {
      const step = command === "cargo" ? "hook-listener-build" : "mobile-build";
      console.error(`[dev-preflight] FAILED step=${step}`);
      return result.status ?? 1;
    }
  }
  return 0;
}

/** 普通 dev 命令链（跨平台既有行为）。 */
function launchNormalDev() {
  say("launch=normal");
  // 先构造唯一参数对象：替身与生产读同一份，防止只修替身。
  const plan = normalDevLaunchPlan();
  if (launchDispatchForTest) {
    launchDispatchForTest(plan);
    return;
  }
  // 2026-12-10：普通 Windows dev 编入真实 Codex 原生文本发送能力（计划 Task 5）。
  // 专用 profile 只由显式入口消费，普通命令**不再**读它选路。
  //
  // 2026-12-12 实测结论：Tauri v2 的 `build.runner` 调用形态是
  //   <cmd> run <runner.args...> <cargo flags...>
  // cargo 子命令 `run` **固定**插在 cmd 与 args 之间。因此无法把「串行包装器」
  // 放到 cargo 之前：无论 cmd 是 bash.exe 还是 cmd.exe，`run` 都会被当成
  // 脚本名/子命令而失败。故普通启动**不注入 runner**（保证 `pnpm tauri:dev`
  // 可用）；串行纪律由本仓库自己的 cargo 调用（测试/检查）继续遵守。
  // Task 5 Step 6 会再按 Tauri CLI runner 支持 `{cmd,args,cwd}` 的形态接线。
  // overlay 是**临时目录**：进程退出时必须清理，否则每次 `pnpm tauri:dev` 都会
  // 在 %TEMP% 留下一个 `tuvis-runner-*`（历史上累积过 151 个）。
  //
  // 两条路径都要挂：
  // * 子进程正常退出 / cargo 失败 ⇒ `runChild` 的 `onExit`（同步 rmSync）；
  // * Ctrl+C / SIGTERM ⇒ 信号处理器显式清理后 `process.exit`；再兜一层
  //   `process.once("exit")`（同步代码在 exit 时仍会执行）。
  const cleanupOverlay = plan.overlay
    ? () => {
        try {
          rmSync(path.dirname(plan.overlay), { recursive: true, force: true });
        } catch {
          /* 已被清理或权限不足：不影响退出语义 */
        }
      }
    : () => {};
  if (plan.overlay) {
    process.once("exit", cleanupOverlay);
    process.once("SIGINT", () => {
      cleanupOverlay();
      process.exit(130);
    });
    process.once("SIGTERM", () => {
      cleanupOverlay();
      process.exit(143);
    });
  }
  const buildStatus = runNormalDevBuilds(plan);
  if (buildStatus !== 0) {
    process.exit(buildStatus);
  }
  // 串行构建：本机在默认并行度下会撞 rustc OOM（2026-12-12 实测 590/592 卡死）。
  // 用 `CARGO_BUILD_JOBS` 而非改 Cargo 配置：只影响本次派发的 cargo 子进程。
  runChild("pnpm", plan.argv, {
    shell: PNPM_SHELL,
    env: { ...process.env, CARGO_BUILD_JOBS: "1" },
    onExit: cleanupOverlay,
  });
}

/** 专用 dev 启动：Windows 上交给 PowerShell 的**独立** `-CodexNativeDev` 函数。 */
function launchDedicatedDev() {
  say("launch=dedicated");
  if (launchDispatchForTest) {
    launchDispatchForTest({ mode: "dedicated" });
    return;
  }
  runChild("powershell", [
    "-NoProfile",
    "-ExecutionPolicy",
    "Bypass",
    "-File",
    path.join(ROOT, "scripts", "run-windows-uia-candidate.ps1"),
    "-CodexNativeDev",
  ]);
}

/** 显式入口（`--codex-native`）：profile 不存在/未启用也是「已请求启动」⇒ 必须拒绝。 */
function runExplicitEntry() {
  if (process.platform !== "win32") {
    fail("codex-native-platform", "codex_native_dev_unsupported_platform");
  }
  const verdict = classifyWindowsProfile(windowsProfileSource());
  if (verdict.verdict === "error") {
    fail("codex-native-profile", verdict.reason);
  }
  if (verdict.verdict !== ProfileVerdict.Declared) {
    // 显式命令本身即「已请求启动」：profile 不存在或合法关闭都必须拒绝。
    fail(
      "codex-native-profile",
      verdict.verdict === ProfileVerdict.Absent
        ? "codex_native_dev_profile_requested_but_absent"
        : "codex_native_dev_profile_not_enabled"
    );
  }
  launchDedicatedDev();
}

/**
 * 默认入口（`--launch`）：**普通命令一律普通启动**（2026-12-10 用户裁决）。
 *
 * 不再读取专用 profile 来选路：profile 只由显式 `--codex-native` 入口消费、
 * 校验并在失败时非零退出。因此本机即使存在合法或损坏的专用 profile，普通
 * `pnpm tauri:dev` 也照旧走普通 preflight + 普通 dev，绝不跳进专用、也不因
 * 它失败。非 Windows 行为完全不变。
 */
async function runDefaultEntry() {
  launchNormalDev();
}

// =============================================================================
// 入口
// =============================================================================

const argv = process.argv.slice(2);

/** 测试可测的内部入口（生产由 `main` 调用）。 */
export async function runDefaultEntryForTest() {
  await runDefaultEntry();
}

/** 测试可测的内部入口：显式专用（失败即非零退出，不回落）。 */
export function runExplicitEntryForTest() {
  runExplicitEntry();
}

/** 主流程（可被测试以「被导入」方式绕开：导入不触发任何副作用）。 */
export async function main(args = argv) {
  const selected = args.find((arg) => arg === "--launch" || arg === "--codex-native");
  // **专用入口不碰普通 dev 的 1420 端口，也不清普通 dev 的预打包缓存**：
  // 专用形态是「受控桌面/mobile 静态快照」，明确没有桌面 HMR，也不借普通 Tauri
  // devUrl；清缓存/接管 1420 属于普通 dev 的事故修复面，与专用启动无关。
  if (selected !== "--codex-native") {
    cleanStaleDepCache();
    killStaleDevApp();
    await takeOverPort();
  }
  if (selected === "--codex-native") {
    runExplicitEntry();
  } else {
    await runDefaultEntry();
  }
}

// 直接执行才进入主流程（dot-source / 被导入时零副作用）。
const invokedDirectly =
  process.argv[1] !== undefined &&
  path.resolve(process.argv[1]) === path.resolve(import.meta.filename ?? "");
if (invokedDirectly) {
  await main(argv);
}
