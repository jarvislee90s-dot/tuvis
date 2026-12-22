// tests/dev-mobile-preflight.test.ts —— `pnpm tauri:dev` 的移动产物前置链回归（N02）。
//
// 缺陷现场：源码已更新（如 `dshRetryScope`、新版回执文案），但 `dist-mobile/`
// 仍是旧构建，`/m` 继续伺服旧入口与旧 hash JS —— 浏览器看到的是旧代码，而开发者
// 以为「源码改了就是新页面」。因此 `tauri:dev` 必须**先构建移动产物**再启动。
//
// 验证真实启动计划里的移动产物、监听器和失败短路；注入进程执行器，不启动桌面。
import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const pkg = JSON.parse(readFileSync(resolve(repoRoot, "package.json"), "utf8")) as {
  scripts: Record<string, string>;
};

describe("tauri:dev 移动产物前置链", () => {
  it("普通入口按移动产物、监听器、桌面的顺序准备", async () => {
    expect(pkg.scripts["tauri:dev"]).toBe("node scripts/dev-preflight.mjs --launch");
    const { normalDevLaunchPlan, runNormalDevBuilds } =
      await import("../scripts/dev-preflight.mjs");
    const plan = normalDevLaunchPlan("darwin");
    const calls: string[][] = [];
    expect(
      runNormalDevBuilds(plan, (command: string, args: string[]) => {
        calls.push([command, ...args]);
        return { status: 0 };
      })
    ).toBe(0);
    expect(calls).toEqual([
      ["pnpm", "build:mobile"],
      [
        "cargo",
        "build",
        "--locked",
        "--manifest-path",
        "src-tauri/Cargo.toml",
        "--bin",
        "tuvis-hook-listener",
        "--features",
        "hook-listener",
      ],
    ]);
    expect(plan.argv.slice(0, 3)).toEqual(["exec", "tauri", "dev"]);
  });

  it("移动构建失败即中止，不构建监听器或启动桌面", async () => {
    const { normalDevLaunchPlan, runNormalDevBuilds } =
      await import("../scripts/dev-preflight.mjs");
    const calls: string[] = [];
    const status = runNormalDevBuilds(normalDevLaunchPlan("darwin"), (command: string) => {
      calls.push(command);
      return { status: 9 };
    });
    expect(status).toBe(9);
    expect(calls).toEqual(["pnpm"]);
  });

  it("build:mobile 产出 dist-mobile 入口 mobile.html（/m 的伺服目标）", () => {
    expect(pkg.scripts["build:mobile"]).toContain("vite.config.mobile.ts");
    const viteConfig = readFileSync(resolve(repoRoot, "vite.config.mobile.ts"), "utf8");
    expect(viteConfig).toContain('"dist-mobile"');
    // 入口 HTML 名由 vite 的 rollup 输入键决定：mobile.html。
    expect(viteConfig).toMatch(/mobile\.html/);
  });
});
