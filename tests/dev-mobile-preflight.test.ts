// tests/dev-mobile-preflight.test.ts —— `pnpm tauri:dev` 的移动产物前置链回归（N02）。
//
// 缺陷现场：源码已更新（如 `dshRetryScope`、新版回执文案），但 `dist-mobile/`
// 仍是旧构建，`/m` 继续伺服旧入口与旧 hash JS —— 浏览器看到的是旧代码，而开发者
// 以为「源码改了就是新页面」。因此 `tauri:dev` 必须**先构建移动产物**再启动。
//
// 验证真实启动计划里的移动产物、监听器和失败短路；注入进程执行器，不启动桌面。
import { readFileSync, rmdirSync, unlinkSync } from "node:fs";
import { tmpdir } from "node:os";
import { basename, dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const pkg = JSON.parse(readFileSync(resolve(repoRoot, "package.json"), "utf8")) as {
  scripts: Record<string, string>;
};

describe("tauri:dev 移动产物前置链", () => {
  it.each([
    ["darwin", "hook-listener,codex-ordinary-native-dev", true],
    ["win32", "hook-listener,windows-codex-ordinary-native-dev", true],
    ["linux", "hook-listener", false],
  ] as const)(
    "%s 先构建移动产物和对应辅助程序，失败即中止",
    async (platform, features, approval) => {
      expect(pkg.scripts["tauri:dev"]).toBe("node scripts/dev-preflight.mjs --launch");
      const { normalDevLaunchPlan, runNormalDevBuilds } =
        await import("../scripts/dev-preflight.mjs");
      const plan = normalDevLaunchPlan(platform);
      const mobile = ["pnpm", "build:mobile"];
      const helpers = [
        "cargo",
        "build",
        "--locked",
        "--manifest-path",
        "src-tauri/Cargo.toml",
        "--bin",
        "tuvis-hook-listener",
        ...(approval ? ["--bin", "tuvis-agy-approval"] : []),
        "--features",
        approval ? "hook-listener,agy-approval-helper" : "hook-listener",
      ];
      const run = (mobileExit: number, helperExit: number | null) => {
        const calls: string[][] = [];
        const status = runNormalDevBuilds(plan, (command: string, args: string[]) => {
          calls.push([command, ...args]);
          return { status: command === "pnpm" ? mobileExit : helperExit };
        });
        return { calls, status };
      };
      try {
        expect(run(0, 0)).toEqual({ status: 0, calls: [mobile, helpers] });
        expect(run(9, 0)).toEqual({ status: 9, calls: [mobile] });
        expect(run(0, 11)).toEqual({ status: 11, calls: [mobile, helpers] });
        expect(run(0, null)).toEqual({ status: 1, calls: [mobile, helpers] });
        const overlay = platform === "win32" && process.platform === "win32";
        if (overlay) expect(plan.overlay).toEqual(expect.any(String));
        else expect(plan.overlay).toBeNull();
        expect(plan.argv).toEqual([
          "exec",
          "tauri",
          "dev",
          "--features",
          features,
          ...(overlay ? ["-c", plan.overlay] : []),
        ]);
      } finally {
        // Windows 的真实计划只在临时目录创建本次 runner 覆盖文件。
        if (plan.overlay) {
          const dir = dirname(plan.overlay);
          expect(dirname(dir)).toBe(tmpdir());
          expect(basename(dir)).toMatch(/^tuvis-runner-/);
          expect(basename(plan.overlay)).toBe("tauri.runner.overlay.json");
          unlinkSync(plan.overlay);
          rmdirSync(dir);
        }
      }
    }
  );

  it("build:mobile 产出 dist-mobile 入口 mobile.html（/m 的伺服目标）", () => {
    expect(pkg.scripts["build:mobile"]).toContain("vite.config.mobile.ts");
    const viteConfig = readFileSync(resolve(repoRoot, "vite.config.mobile.ts"), "utf8");
    expect(viteConfig).toContain('"dist-mobile"');
    // 入口 HTML 名由 vite 的 rollup 输入键决定：mobile.html。
    expect(viteConfig).toMatch(/mobile\.html/);
  });
});
