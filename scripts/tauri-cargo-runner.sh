#!/usr/bin/env bash
# Tauri `build.runner` 适配层（2026-12-10，计划 Task 5 Step 3）。
#
# 背景：Tauri CLI 的 runner 调用形态固定为
#     <runner cmd> <runner args...> run <cargo flags...>
# 即 Cargo 子命令 `run` **固定插在 runner 之后**，无法直接把
# `.tmp-cargo-lock/run.sh` 放到 Cargo 之前。因此本脚本作为中间层：
#   1) 取首参（Tauri 固定传入的 Cargo 子命令，正常为 `run`）作为子命令保留；
#   2) 把其余 Cargo 参数原样附在其后；
#   3) **补 `--manifest-path src-tauri/Cargo.toml`**：Tauri 以 `src-tauri` 为
#      工作目录直接调 cargo，而串行包装器固定在仓根执行（其自身不带
#      manifest 定位），少了这一项会得到「找不到 Cargo.toml」。
#   4) 交给串行包装器（等价于 `cargo run --manifest-path ... <flags>`）。
#
# 纪律：
# * 仍走 `.tmp-cargo-lock/run.sh`，**不**自设 CARGO_TARGET_DIR、不绕锁；
# * 保留 Tauri 传来的全部后续参数与顺序；
# * 只在进程局部的 `-c` overlay 中启用，不写真实 app 配置。
#
# 用法（由 `scripts/tauri.runner.conf.json` 引用）：
#     bash scripts/tauri-cargo-runner.sh run --no-default-features --features ...
set -u

# 工作区根目录来源（绝不硬编码某台机器的绝对路径）：
#
#  **不用 `dirname` / `cd` / `basename` 等外部命令**：Tauri 经 `cmd.exe` 调
# `tauri-cargo-runner.cmd`，垫片用**完整路径**的 Git Bash 启动本脚本时，PATH 里
# 并没有 Git 的 `usr/bin`——`dirname` 会 `command not found`，`cd unknown` 也会
# 「null directory」而静默失败（2026-12-14 实机复现）。
#
#  1) `TUVIS_WORKSPACE_ROOT`：由 `tauri-cargo-runner.cmd` 用 `%~dp0..` 算好传入
#     （cmd 侧不需要任何外部命令）；
#  2) 回退：从本脚本路径文本推导（只删两段后缀 + 反斜杠归一，**不用** dirname/cd，
#     因为垫片用完整路径的 Git Bash 启动本脚本时 PATH 里没有 usr/bin）。
if [ -n "${TUVIS_WORKSPACE_ROOT:-}" ]; then
  ROOT="$TUVIS_WORKSPACE_ROOT"
else
  SELF="${BASH_SOURCE[0]:-$0}"
  SELF="${SELF%/*}"
  SELF="${SELF%/*}"
  ROOT="$SELF"
fi
# 归一：反斜杠 -> 斜杠（两种来源都可能是 Windows 形式）。
# **不用 tr**：同上，垫片启动时 PATH 里没有 Git 的 usr/bin。用 bash 内建的
# 参数替换 + printf 内建生成单个反斜杠（\134 = 0x5C）。
BS=$(printf "\134")
ROOT="${ROOT//$BS//}"
if [ -z "$ROOT" ]; then
  echo "[tauri-cargo-runner] cannot derive workspace root" >&2
  exit 5
fi
MANIFEST="$ROOT/src-tauri/Cargo.toml"

# ---------------------------------------------------------------------------
# PATH 补齐（关键）：本脚本可能由 `cmd.exe -> tauri-cargo-runner.cmd -> 完整路径
# 的 Git Bash` 启动，此时 PATH 里**没有** Git 的 `usr/bin`（也没有 `~/.cargo/bin`）。
# 后果实测：`dirname`/`tr`/`cat`/`rm`/`mkdir`/`sleep`/`cargo` 全部 command not found，
# 且裸 `bash` 会解析到 `C:\Windows\System32\bash.exe`（WSL relay）而失败。
#
# 这里从**当前解释器** `$BASH` 反推 Git 安装根（`<root>/usr/bin/bash.exe`），把
# `usr/bin` 前置；再把 `~/.cargo/bin` 前置（cargo 本体）。已存在则不重复添加。
BS_SLASH="/"
case "$BASH" in
  *"${BS_SLASH}usr${BS_SLASH}bin"*)
    GIT_USR_BIN="${BASH%/*}"          # 去掉 bash.exe，得到 .../usr/bin
    case ":$PATH:" in
      *":$GIT_USR_BIN:"*) ;;
      *) PATH="$GIT_USR_BIN:$PATH" ;;
    esac
    ;;
esac
if [ -d "${HOME:-}/.cargo/bin" ]; then
  case ":$PATH:" in
    *":${HOME}/.cargo/bin:"*) ;;
    *) PATH="${HOME}/.cargo/bin:$PATH" ;;
  esac
fi
export PATH

# ---------------------------------------------------------------------------
# 实机形态（2026-12-12 三次 `pnpm tauri:dev` 实测 + 垫片内参数日志）
#
# Tauri v2 的真实调用是：
#     <runner.cmd> <cargo-subcommand> <runner.args...> <cargo-flags...>
# 即 cargo 子命令被插在 cmd 与 runner.args **之间**。无论把垫片放 cmd 还是
# 放 args，`run` 都会落在错误位置：
#   * `cmd:"cmd.exe", args:["/c", shim]`  ⇒ `cmd.exe run /c shim …`
#     cmd 把 `run` 当命令名 ⇒ `error: unexpected argument '--no-default-features'`
#   * `cmd:"cmd.exe", args:["/d","/c", shim]` ⇒ `cmd.exe run /d /c shim …`
#     同上，且**垫片只收到 flags、收不到 `run`**（实测参数日志证实）。
#
# 因此垫片的职责必须包含「**归一化子命令**」：
#   * 首参是已知 cargo 子命令（`run`/`build`/`test`/…）⇒ 原样用作子命令；
#   * 首参**不是**子命令（本场景：`run` 被 cmd 吞掉）⇒ 补 `run`，
#     把全部已有参数当 cargo flags 传下去。
# 这样无论 Tauri 的插入位置如何，最终都等价于 `cargo run --manifest-path … <flags>`。
# ---------------------------------------------------------------------------

is_cargo_subcommand() {
  case "${1:-}" in
    run|build|test|check|bench|clippy|doc|clean|install|publish|fmt|fix|rustc|metadata|tree|update|vendor|verify-project|version|locate-project|read-manifest|generate-lockfile|pkgid|search|login|logout|new|init|add|remove|uninstall|owner|yank|report)
      return 0 ;;
    *) return 1 ;;
  esac
}

if [ "$#" -eq 0 ]; then
  echo "[tauri-cargo-runner] no cargo command received; refusing to guess" >&2
  exit 2
fi

if is_cargo_subcommand "$1"; then
  subcommand="$1"
  shift
else
  # Tauri 把子命令插在 cmd 与 args 之间而 `cmd.exe` 吞掉了它：补 `run`。
  subcommand="run"
fi

# 避免重复 `--manifest-path`：Tauri 若已传，就不再补（否则 cargo 报重复参数）。
has_manifest=0
for arg in "$@"; do
  case "$arg" in
    --manifest-path|--manifest-path=*) has_manifest=1 ;;
  esac
done

if [ "$has_manifest" -eq 1 ]; then
  exec "$BASH" "$ROOT/.tmp-cargo-lock/run.sh" "$subcommand" "$@"
else
  exec "$BASH" "$ROOT/.tmp-cargo-lock/run.sh" "$subcommand" --manifest-path "$MANIFEST" "$@"
fi
